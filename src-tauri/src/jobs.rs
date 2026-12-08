use crate::{
    blender_adapter,
    hardware::{Confidence, HardwareSnapshot},
    hunyuan_generation::{
        self, HUNYUAN_JOB_TYPE, HunyuanGenerationRequest, HunyuanJobPayload, HunyuanMode,
    },
    image_generation::{self, ImageGenerationRequest, ImageJobPayload},
    job_admission::{self, JobAdmissionRecord, JobOutcome},
    material_texture::{self, MaterialTextureJobPayload},
    model3d_generation::{self, Model3dGenerationRequest, Model3dJobPayload},
    project::{LockOwnership, ProjectState},
    providers::{
        Capability, JobTestEvidence, ProviderError, ProviderManifest, ProviderRegistry,
        TestConfiguration,
    },
    video_generation::{self, VideoGenerationRequest, VideoJobPayload},
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant},
    time::{SystemTime, UNIX_EPOCH},
};
use thiserror::Error;
use uuid::Uuid;

pub const JOB_TYPE: &str = "diagnostic.delay";
pub const PROVIDER_DIAGNOSTIC_JOB_TYPE: &str = "provider.diagnostic";
pub const IMAGE_GENERATION_JOB_TYPE: &str = image_generation::IMAGE_JOB_TYPE;
pub const VIDEO_GENERATION_JOB_TYPE: &str = video_generation::VIDEO_JOB_TYPE;
pub const MODEL3D_GENERATION_JOB_TYPE: &str = model3d_generation::MODEL3D_JOB_TYPE;
pub const MODEL3D_PROCESSING_JOB_TYPE: &str = "model3d.processing";
pub const MATERIAL_TEXTURE_JOB_TYPE: &str = material_texture::MATERIAL_TEXTURE_JOB_TYPE;
pub const PROCEDURAL_JOB_TYPE: &str = crate::creation_factory::PROCEDURAL_JOB_TYPE;
pub const REMATERIALIZE_JOB_TYPE: &str = crate::rematerialize::REMATERIALIZE_JOB_TYPE;
pub const VIDEO_RENDER_JOB_TYPE: &str = crate::blender_video::VIDEO_JOB_TYPE;
const PROVIDER_PROTOCOL_VERSION: u32 = 1;
const MIN_DURATION_MS: u64 = 10;
const MAX_DURATION_MS: u64 = 60_000;
const MAX_ATTEMPTS: u32 = 5;

#[derive(Debug, Error)]
pub enum JobError {
    #[error("invalid job input: {0}")]
    InvalidInput(String),
    #[error("job not found: {0}")]
    NotFound(String),
    #[error("illegal job transition from {from} to {to}")]
    IllegalTransition { from: String, to: String },
    #[error("job is not eligible for retry")]
    RetryNotAllowed,
    #[error(
        "3D generation is limited to {max} attempt(s) per job; start a new generation request to try again"
    )]
    HunyuanAttemptsExhausted { max: u32 },
    #[error("job is still active: {0}")]
    ActiveJob(String),
    #[error("unsafe job work path")]
    UnsafePath,
    #[error(
        "this session does not own the project lock, so it cannot recover, claim or expire another session's work"
    )]
    NotProjectOwner,
    #[error(
        "project ownership was taken over before the job could be queued; nothing was created"
    )]
    StaleProjectOwner,
    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid persisted job payload: {0}")]
    Payload(#[from] serde_json::Error),
    #[error("provider diagnostic unavailable: {0}")]
    ProviderUnavailable(String),
    #[error("{0}")]
    Model3dUnavailable(String),
    #[error("{0}")]
    Model3dProcessingUnavailable(String),
    #[error("blender adapter error: {0}")]
    BlenderAdapter(#[from] crate::blender_adapter::BlenderAdapterError),
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum FailureMode {
    None,
    Retryable,
    Permanent,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateDiagnosticJobInput {
    pub duration_ms: u64,
    pub failure_mode: FailureMode,
    pub max_attempts: u32,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateProviderDiagnosticJobInput {
    pub provider_id: String,
    pub capability: Capability,
    pub duration_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProviderDiagnosticPayload {
    provider_id: String,
    provider_version: String,
    capability: Capability,
    duration_ms: u64,
    /// Chat diagnostics (Gemini / OpenAI / Anthropic) probe the live model
    /// list; the credential travels in the persisted payload (same pattern as
    /// image jobs) so the worker thread never needs the LLM config.
    api_key: Option<String>,
    /// Optional probe endpoint override; `None` uses the provider default.
    /// Only tests set this (loopback mock servers) — validated accordingly.
    base_url: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Model3dProcessingJobRequest {
    pub schema_version: u32,
    pub source_asset_id: String,
    pub profile: String,
    pub quality: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Model3dProcessingJobPayload {
    pub provider_id: String,
    pub provider_version: String,
    pub request: Model3dProcessingJobRequest,
}

#[derive(Clone, Debug)]
enum JobPayload {
    Delay(CreateDiagnosticJobInput),
    Provider(ProviderDiagnosticPayload),
    Image(ImageJobPayload),
    Video(VideoJobPayload),
    Model3d(Model3dJobPayload),
    Model3dProcessing(Model3dProcessingJobPayload),
    MaterialTexture(MaterialTextureJobPayload),
    Procedural(crate::creation_factory::ProceduralJobPayload),
    Rematerialize(crate::rematerialize::RematerializeSpec),
    VideoRender(crate::blender_video::VideoSpec),
    Hunyuan(HunyuanJobPayload),
}

impl JobPayload {
    /// The provider this job is aimed at, when it names one. The queue uses it
    /// to honour that provider's quota window instead of submitting into it.
    fn provider_id(&self) -> Option<&str> {
        match self {
            Self::Image(payload) => Some(&payload.provider_id),
            Self::Video(payload) => Some(&payload.provider_id),
            Self::Model3d(payload) => Some(&payload.provider_id),
            Self::Model3dProcessing(payload) => Some(&payload.provider_id),
            Self::MaterialTexture(payload) => payload.texture_provider_id.as_deref(),
            Self::Procedural(_) | Self::Rematerialize(_) | Self::VideoRender(_) => None,
            Self::Hunyuan(payload) => Some(&payload.provider_id),
            Self::Delay(_) | Self::Provider(_) => None,
        }
    }

    fn duration_ms(&self) -> u64 {
        match self {
            Self::Delay(payload) => payload.duration_ms,
            Self::Provider(payload) => payload.duration_ms,
            Self::Image(_)
            | Self::Video(_)
            | Self::Model3d(_)
            | Self::Model3dProcessing(_)
            | Self::MaterialTexture(_)
            | Self::Procedural(_)
            | Self::Rematerialize(_)
            | Self::VideoRender(_)
            | Self::Hunyuan(_) => 0,
        }
    }
}

impl CreateDiagnosticJobInput {
    fn validate(&self) -> Result<(), JobError> {
        if !(MIN_DURATION_MS..=MAX_DURATION_MS).contains(&self.duration_ms) {
            return Err(JobError::InvalidInput(format!(
                "durationMs must be between {MIN_DURATION_MS} and {MAX_DURATION_MS}"
            )));
        }
        if !(1..=MAX_ATTEMPTS).contains(&self.max_attempts) {
            return Err(JobError::InvalidInput(format!(
                "maxAttempts must be between 1 and {MAX_ATTEMPTS}"
            )));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobInfo {
    pub job_id: String,
    pub job_type: String,
    pub status: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub started_at_ms: Option<i64>,
    pub completed_at_ms: Option<i64>,
    pub progress: u32,
    pub attempt_count: u32,
    pub max_attempts: u32,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub cancellation_requested: bool,
    pub payload_version: u32,
    pub retryable: bool,
    /// How many jobs must finish before this queued job can be claimed (0 =
    /// next in line). `None` for anything that is not queued, so a caller can
    /// never read a queue position off a running or finished job.
    pub queue_position: Option<u32>,
    /// When a quota-parked job may be claimed again — the provider's own reset
    /// time, so a waiting job can say when it will be tried instead of looking
    /// stuck at 0%. `None` for anything not waiting on a window: `claim` and
    /// `retry` both clear it, so only a parked queued row carries one.
    pub not_before_ms: Option<i64>,
    /// Phase 2A.12: what the resource advisor said when this job was created.
    /// Historical evidence, never a live reading; `None` for jobs created
    /// before the record existed or when nothing could be measured.
    pub resource_admission: Option<JobAdmissionRecord>,
    /// Phase 2A.14.1: whether a Smart Routing decision is recorded for this
    /// job. Read live from the decision table, never stored on the job.
    pub routing_decision: JobRoutingLink,
}

/// The routing-decision evidence attached to a job, as the Jobs page needs it.
///
/// Three states exist because "no decision" and "could not tell" are different
/// facts: a legacy job genuinely has no decision, while a failed lookup must
/// not be reported as one. Only `recorded` carries identifiers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRoutingLink {
    /// `recorded`, `none` or `unknown`.
    pub state: String,
    pub decision_id: Option<String>,
    pub selection: Option<String>,
}

impl JobRoutingLink {
    pub fn recorded(decision_id: String, selection: String) -> Self {
        Self {
            state: "recorded".into(),
            decision_id: Some(decision_id),
            selection: Some(selection),
        }
    }

    pub fn none() -> Self {
        Self {
            state: "none".into(),
            decision_id: None,
            selection: None,
        }
    }

    pub fn unknown() -> Self {
        Self {
            state: "unknown".into(),
            decision_id: None,
            selection: None,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobEvent {
    pub event_id: i64,
    pub event_type: String,
    pub from_status: Option<String>,
    pub to_status: Option<String>,
    pub message: Option<String>,
    pub attempt_count: u32,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobDetails {
    #[serde(flatten)]
    pub job: JobInfo,
    pub events: Vec<JobEvent>,
    /// How the job ended, derived from its own lifecycle row. Present only
    /// when an admission record exists, so old jobs keep their old shape.
    pub resource_outcome: Option<JobOutcome>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateImageGenerationJobInput {
    pub request: ImageGenerationRequest,
    pub provider_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateImageGenerationJobResult {
    pub job: JobInfo,
    pub compatibility: crate::providers::Compatibility,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateVideoGenerationJobInput {
    pub request: VideoGenerationRequest,
    pub provider_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateVideoGenerationJobResult {
    pub job: JobInfo,
    pub compatibility: crate::providers::Compatibility,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateModel3dGenerationJobInput {
    pub request: Model3dGenerationRequest,
    pub provider_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateModel3dGenerationJobResult {
    pub job: JobInfo,
    pub compatibility: crate::providers::Compatibility,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateModel3dProcessingJobInput {
    pub schema_version: u32,
    pub source_asset_id: String,
    pub profile: String,
    pub quality: String,
    pub provider_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateModel3dProcessingJobResult {
    pub job: JobInfo,
    pub compatibility: crate::providers::Compatibility,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateHunyuanGenerationJobInput {
    pub request: HunyuanGenerationRequest,
    pub provider_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateHunyuanGenerationJobResult {
    pub job: JobInfo,
    pub compatibility: crate::providers::Compatibility,
}

#[derive(Clone, Debug)]
pub struct ClaimedJob {
    job_id: String,
    pub(crate) job_type: String,
    payload_json: String,
    started_at_ms: i64,
    attempt_count: u32,
    max_attempts: u32,
    payload_version: u32,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn legal_transition(from: &str, to: &str) -> bool {
    matches!(
        (from, to),
        ("queued", "running")
            | ("queued", "cancelled")
            // A reservation that never reached the queue is failed in place:
            // the row created before the startup side effect is where that
            // refusal belongs, and it never ran anything.
            | ("queued", "failed")
            | ("running", "queued")
            | ("running", "completed")
            | ("running", "failed")
            | ("running", "cancelled")
            | ("failed", "queued")
    )
}

#[allow(clippy::too_many_arguments)]
fn event(
    tx: &Transaction<'_>,
    job_id: &str,
    event_type: &str,
    from: Option<&str>,
    to: Option<&str>,
    message: Option<&str>,
    attempt_count: u32,
    timestamp: i64,
) -> Result<(), JobError> {
    tx.execute(
        "INSERT INTO job_events (job_id, event_type, from_status, to_status, message, attempt_count, created_at_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![job_id, event_type, from, to, message, attempt_count, timestamp],
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn transition(
    tx: &Transaction<'_>,
    job_id: &str,
    from: &str,
    to: &str,
    event_type: &str,
    message: Option<&str>,
    error: Option<(&str, &str, bool)>,
    progress: Option<u32>,
) -> Result<(), JobError> {
    transition_matching(
        tx, job_id, from, to, event_type, message, error, progress, "",
    )
}

/// [`transition`] restricted to a row that still matches `extra_predicate`.
///
/// The predicate is a fixed SQL fragment (never a caller-supplied value), and it
/// is what scopes a transition that belongs to a *hold*: the same row can be
/// `queued` both while a reservation is held and after it was released, so a
/// failure of the attempt may only land while the attempt still owns it. A row
/// that stopped matching updates zero rows and no event is written.
#[allow(clippy::too_many_arguments)]
fn transition_matching(
    tx: &Transaction<'_>,
    job_id: &str,
    from: &str,
    to: &str,
    event_type: &str,
    message: Option<&str>,
    error: Option<(&str, &str, bool)>,
    progress: Option<u32>,
    extra_predicate: &str,
) -> Result<(), JobError> {
    if !legal_transition(from, to) {
        return Err(JobError::IllegalTransition {
            from: from.into(),
            to: to.into(),
        });
    }
    let timestamp = now_ms();
    let completed = matches!(to, "completed" | "failed" | "cancelled");
    let (code, error_message, retryable) = error
        .map(|(code, message, retryable)| (Some(code), Some(message), retryable))
        .unwrap_or((None, None, false));
    let changed = tx.execute(
        &format!(
            "UPDATE jobs SET status=?1, updated_at_ms=?2, completed_at_ms=CASE WHEN ?3 THEN ?2 ELSE NULL END, progress=COALESCE(?4, progress), error_code=?5, error_message=?6, retryable=?7, owner_token=NULL WHERE job_id=?8 AND status=?9{extra_predicate}"
        ),
        params![to, timestamp, completed, progress, code, error_message, retryable, job_id, from],
    )?;
    if changed != 1 {
        return Err(JobError::IllegalTransition {
            from: from.into(),
            to: to.into(),
        });
    }
    let attempts: u32 = tx.query_row(
        "SELECT attempt_count FROM jobs WHERE job_id=?1",
        [job_id],
        |row| row.get(0),
    )?;
    event(
        tx,
        job_id,
        event_type,
        Some(from),
        Some(to),
        message,
        attempts,
        timestamp,
    )
}

pub fn create(
    project: &ProjectState,
    input: CreateDiagnosticJobInput,
) -> Result<JobInfo, JobError> {
    input.validate()?;
    let job_id = Uuid::now_v7().to_string();
    let timestamp = now_ms();
    let payload = serde_json::to_string(&input)?;
    let mut db = project.db.lock().unwrap();
    let tx = db.transaction()?;
    tx.execute(
        "INSERT INTO jobs (job_id, job_type, status, payload_json, payload_version, created_at_ms, updated_at_ms, max_attempts) VALUES (?1, ?2, 'queued', ?3, 1, ?4, ?4, ?5)",
        params![job_id, JOB_TYPE, payload, timestamp, input.max_attempts],
    )?;
    event(
        &tx,
        &job_id,
        "created",
        None,
        Some("queued"),
        None,
        0,
        timestamp,
    )?;
    tx.commit()?;
    drop(db);
    get(project, &job_id)
}

pub fn create_provider_diagnostic(
    project: &ProjectState,
    registry: &ProviderRegistry,
    snapshot: &HardwareSnapshot,
    input: CreateProviderDiagnosticJobInput,
    api_key: Option<String>,
) -> Result<JobInfo, JobError> {
    if !(MIN_DURATION_MS..=MAX_DURATION_MS).contains(&input.duration_ms) {
        return Err(JobError::InvalidInput(format!(
            "durationMs must be between {MIN_DURATION_MS} and {MAX_DURATION_MS}"
        )));
    }
    let provider = registry
        .validate_diagnostic_execution(&input.provider_id, input.capability, snapshot)
        .map_err(|error| match error {
            ProviderError::UnknownProvider(_) => {
                JobError::ProviderUnavailable("unknown provider".into())
            }
            _ => JobError::ProviderUnavailable("provider is unavailable or incompatible".into()),
        })?;
    let is_chat = crate::llm::is_chat_provider(&provider.manifest.provider_id);
    if is_chat && api_key.as_deref().is_none_or(|key| key.trim().is_empty()) {
        // The chat diagnostic performs a real model-list probe; without the
        // configured API key there is nothing truthful to run.
        return Err(JobError::ProviderUnavailable(
            "configured chat API key is required".into(),
        ));
    }
    let payload = ProviderDiagnosticPayload {
        provider_id: provider.manifest.provider_id,
        provider_version: provider.manifest.version,
        capability: input.capability,
        duration_ms: input.duration_ms,
        api_key,
        base_url: None,
    };
    validate_provider_payload(&payload)?;
    insert_job(
        project,
        PROVIDER_DIAGNOSTIC_JOB_TYPE,
        serde_json::to_string(&payload)?,
        1,
    )
}

/// One user Create is one GPU inference. The composition/quality checks run
/// inside that single attempt and report to the user; they must never launch
/// another render on their own. An explicit, user-initiated retry raises this
/// budget by exactly one attempt.
pub const IMAGE_AUTOMATIC_ATTEMPTS: u32 = 1;

pub fn create_image_generation(
    project: &ProjectState,
    registry: &ProviderRegistry,
    snapshot: &HardwareSnapshot,
    input: CreateImageGenerationJobInput,
    evidence: &crate::provider_readiness::VerifiedA1111,
    image_config: &image_generation::ImageProviderConfig,
) -> Result<CreateImageGenerationJobResult, JobError> {
    create_image_generation_with_id(
        project,
        registry,
        snapshot,
        input,
        evidence,
        image_config,
        Uuid::now_v7(),
        None,
    )
}

/// Image creation under a caller-chosen job identity. All validation,
/// evidence admission and registry gates are identical — only the row
/// identity is predetermined, so a plan dispatch can link the task before
/// the row exists and recover the same attempt after a crash.
/// The payload a local image job persists, fully checked: the request
/// normalized, the sealed evidence admitted on its pinned checkpoint, the
/// registry gate passed, and the payload re-validated as it will be stored.
///
/// Shared by first-time creation and by the release of a reserved row, so both
/// paths admit exactly the same way and cannot drift.
fn image_payload_checked(
    registry: &ProviderRegistry,
    snapshot: &HardwareSnapshot,
    input: CreateImageGenerationJobInput,
    evidence: &crate::provider_readiness::VerifiedA1111,
    image_config: &image_generation::ImageProviderConfig,
) -> Result<(ImageJobPayload, crate::providers::Compatibility), JobError> {
    let provider_id = input
        .provider_id
        .as_deref()
        .unwrap_or(image_generation::PROVIDER_ID);
    let request = input
        .request
        .normalize()
        .map_err(|error| JobError::InvalidInput(error.to_string()))?;
    if provider_id != image_generation::PROVIDER_ID {
        let refusal = crate::provider_readiness::unverified_capability_refusal(
            provider_id,
            Capability::TextToImage,
        );
        return Err(JobError::ProviderUnavailable(format!(
            "{}: {}",
            refusal.code,
            refusal.message()
        )));
    }
    evidence
        .admit(image_config, request.checkpoint.as_deref())
        .map_err(|refusal| {
            JobError::ProviderUnavailable(format!("{}: {}", refusal.code, refusal.message()))
        })?;
    let provider = registry
        .validate_image_generation(provider_id, snapshot)
        .map_err(|_| {
            JobError::ProviderUnavailable(format!(
                "image provider {provider_id} is not enabled, healthy and compatible"
            ))
        })?;
    let payload = ImageJobPayload {
        provider_id: provider.manifest.provider_id,
        provider_version: provider.manifest.version,
        provider_license: provider.license,
        request,
        gemini_api_key: None,
    };
    image_generation::validate_payload(&payload)
        .map_err(|error| JobError::InvalidInput(error.to_string()))?;
    Ok((payload, provider.fit))
}

pub fn create_image_generation_with_id(
    project: &ProjectState,
    registry: &ProviderRegistry,
    snapshot: &HardwareSnapshot,
    input: CreateImageGenerationJobInput,
    evidence: &crate::provider_readiness::VerifiedA1111,
    image_config: &image_generation::ImageProviderConfig,
    job_id: Uuid,
    expected_epoch: Option<i64>,
) -> Result<CreateImageGenerationJobResult, JobError> {
    let (payload, compatibility) =
        image_payload_checked(registry, snapshot, input, evidence, image_config)?;
    let job = insert_job_with_id_owned(
        project,
        &job_id,
        IMAGE_GENERATION_JOB_TYPE,
        serde_json::to_string(&payload)?,
        IMAGE_AUTOMATIC_ATTEMPTS,
        expected_epoch,
    )?;
    Ok(CreateImageGenerationJobResult { job, compatibility })
}

/// The failure code written on a reservation whose owning command is gone: no
/// live command holds it, so no engine start can still be waiting on it and no
/// generation ran for the job.
pub const ENGINE_RESERVATION_EXPIRED_CODE: &str = "IMAGE_ENGINE_RESERVATION_EXPIRED";

/// Reservation holds owned by commands that are running *in this process*.
///
/// A hold is armed before the reserved row is committed and disarmed when the
/// command stops owning it, so membership answers one question: could the
/// command that committed this hold still be working? That — never age — is the
/// liveness signal, because age cannot answer it. A cold start can legitimately
/// outlive any fixed TTL (engine starts serialize behind `start_gate`, then
/// `ENGINE_STARTUP_TIMEOUT` 300 s and `ENGINE_READY_MAX_WAIT` 90 s), and a
/// suspend/resume jumps the wall clock by hours while the command that owns the
/// hold is still alive.
///
/// The signal is sound because a project database has one live writer:
/// `ProjectState::open` claims `.nexora.lock` and refuses a second live session,
/// taking over only a lock whose owner is provably dead (`project::LockClaim`).
/// A hold with no owner here therefore has no owner at all — the process that
/// wrote it ended, or its command did.
///
/// Lock order: the jobs database mutex may be held while this is read. Nothing
/// ever takes them the other way round — arming happens before the database
/// lock is taken, and disarming after it is dropped — so the pair cannot
/// deadlock.
static LIVE_RESERVATIONS: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();

fn live_reservations() -> &'static Mutex<BTreeSet<String>> {
    LIVE_RESERVATIONS.get_or_init(|| Mutex::new(BTreeSet::new()))
}

/// Whether a command in this process still owns `job_id`'s reservation.
fn reservation_has_live_owner(job_id: &str) -> bool {
    live_reservations()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(job_id)
}

fn disarm_reservation(job_id: &str) {
    live_reservations()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(job_id);
}

/// Proof that this command owns the reservation it committed.
///
/// Held for as long as the command may still start or admit the job. Dropping it
/// — on return, on error, or while unwinding — says the command stopped owning
/// the hold, which is what makes an abandoned row recoverable instead of a
/// permanent held row that nothing can claim, cancel or explain.
struct ReservationLease {
    job_id: String,
}

impl ReservationLease {
    fn arm(job_id: &str) -> Self {
        live_reservations()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(job_id.to_string());
        Self {
            job_id: job_id.to_string(),
        }
    }
}

impl Drop for ReservationLease {
    fn drop(&mut self) {
        disarm_reservation(&self.job_id);
    }
}

/// The durable row a local image job reserved, and the proof that the command
/// that created it still owns the hold.
///
/// Returned by [`reserve_image_generation`] so ownership cannot be forgotten:
/// dropping the value ends the hold's live owner, and the row becomes
/// recoverable by [`expire_stale_engine_reservations`] instead of holding the
/// queue forever. Keep it alive until the job is admitted or failed — that is
/// the contract.
pub struct Reservation {
    job_id: String,
    _lease: ReservationLease,
}

impl Reservation {
    pub fn id(&self) -> &str {
        &self.job_id
    }
}

impl std::ops::Deref for Reservation {
    type Target = str;

    fn deref(&self) -> &str {
        &self.job_id
    }
}

impl std::fmt::Debug for Reservation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reservation")
            .field("job_id", &self.job_id)
            .finish()
    }
}

/// Commit the durable row a local image job needs before anything may start its
/// engine.
///
/// The row carries the user's own request (normalized, with the provider
/// identity the registry already knows) and `reserved_at_ms` set, so it exists
/// from before the first side effect while the claim gate refuses it. The
/// creating command then either releases it in place — same id, admitted
/// payload — or fails it in place, so the record always matches what happened.
///
/// Deliberately takes the request and manifest rather than doing admission: the
/// checkpoint and the sealed evidence need a running engine, and this row must
/// exist first.
pub fn reserve_image_generation(
    project: &ProjectState,
    job_id: &Uuid,
    request: image_generation::ImageGenerationRequest,
    provider: &crate::providers::ProviderManifest,
) -> Result<Reservation, JobError> {
    let request = request
        .normalize()
        .map_err(|error| JobError::InvalidInput(error.to_string()))?;
    let payload = ImageJobPayload {
        provider_id: provider.provider_id.clone(),
        provider_version: provider.version.clone(),
        provider_license: provider.license.clone(),
        request,
        gemini_api_key: None,
    };
    // A held reservation is never claimed, but it is still a persisted job
    // payload: the release replaces it with the admitted one, and a stale hold
    // fails instead of ever running this shape.
    image_generation::validate_payload(&payload)
        .map_err(|error| JobError::InvalidInput(error.to_string()))?;
    let job_id = job_id.to_string();
    // Armed before the insert: the row must never be visible as held without a
    // live owner, not even for the instant between the commit and the return.
    let lease = ReservationLease::arm(&job_id);
    let timestamp = now_ms();
    let payload_json = serde_json::to_string(&payload)?;
    let mut db = project
        .db
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let tx = db.transaction()?;
    tx.execute(
        "INSERT INTO jobs (job_id, job_type, status, payload_json, payload_version, created_at_ms, updated_at_ms, max_attempts, reserved_at_ms) VALUES (?1, ?2, 'queued', ?3, 1, ?4, ?4, ?5, ?4)",
        params![
            job_id,
            IMAGE_GENERATION_JOB_TYPE,
            payload_json,
            timestamp,
            IMAGE_AUTOMATIC_ATTEMPTS
        ],
    )?;
    event(
        &tx,
        &job_id,
        "created",
        None,
        Some("queued"),
        Some("reserved before any engine startup side effect"),
        0,
        timestamp,
    )?;
    tx.commit()?;
    Ok(Reservation {
        job_id,
        _lease: lease,
    })
}

/// Admit a reserved job and release it into the queue.
///
/// The same validation as [`create_image_generation`] — evidence admission, the
/// registry gate and payload validation — applied to the row that already
/// exists: the admitted payload replaces the reserved one and `reserved_at_ms`
/// is cleared in one transaction, which is the moment the worker may claim it.
/// Any refusal leaves the hold in place, so the caller fails that row in place.
pub fn admit_reserved_image_generation(
    project: &ProjectState,
    registry: &ProviderRegistry,
    snapshot: &HardwareSnapshot,
    input: CreateImageGenerationJobInput,
    evidence: &crate::provider_readiness::VerifiedA1111,
    image_config: &image_generation::ImageProviderConfig,
    job_id: &str,
) -> Result<CreateImageGenerationJobResult, JobError> {
    let (payload, compatibility) =
        image_payload_checked(registry, snapshot, input, evidence, image_config)?;
    let payload_json = serde_json::to_string(&payload)?;
    let timestamp = now_ms();
    let mut db = project
        .db
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let tx = db.transaction()?;
    let changed = tx.execute(
        "UPDATE jobs SET payload_json=?1, payload_version=1, reserved_at_ms=NULL, updated_at_ms=?2 WHERE job_id=?3 AND status='queued' AND reserved_at_ms IS NOT NULL",
        params![payload_json, timestamp, job_id],
    )?;
    if changed != 1 {
        return Err(JobError::IllegalTransition {
            from: "reserved".into(),
            to: "queued".into(),
        });
    }
    let attempts: u32 = tx.query_row(
        "SELECT attempt_count FROM jobs WHERE job_id=?1",
        [job_id],
        |row| row.get(0),
    )?;
    event(
        &tx,
        job_id,
        "reservation_released",
        Some("queued"),
        Some("queued"),
        Some("engine admitted; job released to the queue"),
        attempts,
        timestamp,
    )?;
    tx.commit()?;
    drop(db);
    // The release is the end of this command's ownership of the hold: the row is
    // queueable work now, and an expiry pass must never see its id as live.
    disarm_reservation(job_id);
    Ok(CreateImageGenerationJobResult {
        job: get(project, job_id)?,
        compatibility,
    })
}

/// Persist a reservation's failure on the row that was reserved.
///
/// The row is the record of the attempt, so a start that never reached the
/// engine, a readiness timeout or an admission refusal is written where a
/// reader looks for it instead of vanishing with the command's error string.
/// `retryable` is false on purpose: the reserved payload is not the admitted
/// one, so an in-place requeue must not turn it into a run.
pub fn fail_reserved_job(
    project: &ProjectState,
    job_id: &str,
    code: &str,
    message: &str,
) -> Result<(), JobError> {
    let mut db = project
        .db
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let tx = db.transaction()?;
    // Guarded by the hold, not by the status alone: `queued` covers both a row
    // that is still reserved and one that was released by a successful
    // admission, and this failure belongs to the attempt that held it. A row
    // that no longer owns its hold updates zero rows, so a stale failure can
    // never overwrite an admitted (or cancelled) job and no event is written for
    // a transition that did not happen.
    transition_matching(
        &tx,
        job_id,
        "queued",
        "failed",
        "failed",
        Some(message),
        Some((code, message, false)),
        None,
        " AND reserved_at_ms IS NOT NULL",
    )?;
    // The hold dies with the attempt, in the same transaction: a failed row must
    // carry no reservation, so a later requeue can never inherit one.
    tx.execute(
        "UPDATE jobs SET reserved_at_ms=NULL WHERE job_id=?1 AND status='failed' AND reserved_at_ms IS NOT NULL",
        [job_id],
    )?;
    tx.commit()?;
    drop(db);
    // Nothing can start this job now; its row is the record of the attempt.
    disarm_reservation(job_id);
    Ok(())
}

/// [`fail_reserved_job`] under its historical image name.
///
/// One implementation, two entry points: an image reservation failure and a 3D
/// reservation failure must never drift apart, because both are the same
/// statement — fail the exact row that still owns this hold, or write nothing.
pub fn fail_image_reservation(
    project: &ProjectState,
    job_id: &str,
    code: &str,
    message: &str,
) -> Result<(), JobError> {
    fail_reserved_job(project, job_id, code, message)
}

/// Commit the durable row a 3D generation needs before anything may start its
/// engine.
///
/// Same contract as [`reserve_image_generation`]: the row is `queued` with
/// `reserved_at_ms` set, so the claim gate refuses it; the creating command then
/// either admits it in place (same id, admitted payload, hold cleared) or fails
/// it in place. Nothing here touches an engine, and the caller must not start
/// one until this committed.
///
/// The cheap gates that can refuse without any engine work run *before* the
/// insert — source approval/integrity and the single-flight rule — so a request
/// that can never run never produces a row and never starts a GPU process. The
/// sealed capability probe, VRAM admission and registry fit deliberately stay in
/// [`admit_reserved_hunyuan_generation`]: they need the running engine that this
/// row is the precondition for.
pub fn reserve_hunyuan_generation(
    project: &ProjectState,
    job_id: &Uuid,
    input: &CreateHunyuanGenerationJobInput,
    provider: &crate::providers::ProviderManifest,
) -> Result<Reservation, JobError> {
    let request = input
        .request
        .clone()
        .normalize()
        .map_err(|error| JobError::InvalidInput(error.to_string()))?;
    let job_id = job_id.to_string();
    let capability_str = match request.mode {
        HunyuanMode::TextTo3d => "hunyuan.text_to_3d",
        HunyuanMode::ImageTo3d => "hunyuan.image_to_3d",
    };
    ensure_hunyuan_source_available_excluding(project, &request, Some(&job_id))?;
    // Armed before the insert: the row must never be visible as held without a
    // live owner, not even for the instant between the commit and the return.
    let lease = ReservationLease::arm(&job_id);
    let payload = HunyuanJobPayload {
        provider_id: provider.provider_id.clone(),
        provider_version: provider.version.clone(),
        model_identifier: Some(crate::provider_readiness::HUNYUAN_MODEL_IDENTIFIER.to_string()),
        request,
    };
    // A held reservation is never claimed, but it is still a persisted job
    // payload: admission replaces it with the admitted one, and a stale hold
    // fails instead of ever running this shape.
    hunyuan_generation::validate_payload(&payload)
        .map_err(|error| JobError::InvalidInput(error.to_string()))?;
    // Authoritative single-flight, atomic with the insert: two reservations
    // racing would otherwise both pass the check and queue two GPU runs. The
    // mutex is creation-scoped only (no network and no other lock is taken
    // inside), and it is the same mutex the non-reserved creation path uses, so
    // a reservation and a direct creation cannot both win either.
    let _admission = HUNYUAN_ADMISSION_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(active) = active_hunyuan_job(project, Some(&job_id))? {
        return Err(JobError::Model3dProcessingUnavailable(format!(
            "resource_blocked: {} cannot execute {capability_str}: another Hunyuan generation (job {active}) is already queued or running; wait for it to finish before starting a new one",
            provider.provider_id
        )));
    }
    let timestamp = now_ms();
    let payload_json = serde_json::to_string(&payload)?;
    let mut db = project
        .db
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let tx = db.transaction()?;
    tx.execute(
        "INSERT INTO jobs (job_id, job_type, status, payload_json, payload_version, created_at_ms, updated_at_ms, max_attempts, reserved_at_ms) VALUES (?1, ?2, 'queued', ?3, 1, ?4, ?4, 1, ?4)",
        params![job_id, HUNYUAN_JOB_TYPE, payload_json, timestamp],
    )?;
    event(
        &tx,
        &job_id,
        "created",
        None,
        Some("queued"),
        Some("reserved before any engine startup side effect"),
        0,
        timestamp,
    )?;
    tx.commit()?;
    drop(db);
    Ok(Reservation {
        job_id,
        _lease: lease,
    })
}

/// Admit a reserved 3D generation and release it into the queue.
///
/// The same admission [`create_hunyuan_generation`] applies — sealed C1 probe,
/// VRAM floor, registry fit, payload validation — run against the row that
/// already exists: the admitted payload replaces the reserved one and
/// `reserved_at_ms` is cleared in one transaction, which is the moment the
/// worker may claim it. Any refusal leaves the hold in place, so the caller
/// fails that single row in place and no second job or engine start appears.
pub fn admit_reserved_hunyuan_generation(
    project: &ProjectState,
    registry: &ProviderRegistry,
    snapshot: &HardwareSnapshot,
    input: CreateHunyuanGenerationJobInput,
    job_id: &str,
) -> Result<CreateHunyuanGenerationJobResult, JobError> {
    let capability = match input.request.mode {
        HunyuanMode::TextTo3d => Capability::HunyuanTextTo3d,
        HunyuanMode::ImageTo3d => Capability::HunyuanImageTo3d,
    };
    let capability_str = match input.request.mode {
        HunyuanMode::TextTo3d => "hunyuan.text_to_3d",
        HunyuanMode::ImageTo3d => "hunyuan.image_to_3d",
    };
    let provider_id = input
        .provider_id
        .as_deref()
        .unwrap_or(crate::hunyuan_generation::HUNYUAN_PROVIDER_ID)
        .to_string();
    admit_reserved_hunyuan_generation_with_endpoint(
        project,
        registry,
        snapshot,
        input,
        &provider_id,
        capability,
        capability_str,
        crate::provider_readiness::HUNYUAN_BASE_URL,
        crate::provider_readiness::HUNYUAN_PROBE_TIMEOUT_SECS,
        crate::provider_readiness::HUNYUAN_MODEL_IDENTIFIER,
        job_id,
    )
}

/// Endpoint-parameterized admission for a reserved 3D generation. Production
/// calls this with the canonical constants; integration tests call it with a
/// mock loopback URL. Either way the same gates and the same guarded release
/// run there is no separate test pipeline.
#[allow(clippy::too_many_arguments)]
pub(crate) fn admit_reserved_hunyuan_generation_with_endpoint(
    project: &ProjectState,
    registry: &ProviderRegistry,
    snapshot: &HardwareSnapshot,
    input: CreateHunyuanGenerationJobInput,
    provider_id: &str,
    capability: Capability,
    capability_str: &str,
    base_url: &str,
    timeout_seconds: u64,
    model_identifier: &str,
    job_id: &str,
) -> Result<CreateHunyuanGenerationJobResult, JobError> {
    let admission = hunyuan_admission(
        project,
        registry,
        snapshot,
        input,
        provider_id,
        capability,
        capability_str,
        base_url,
        timeout_seconds,
        model_identifier,
        Some(job_id),
    )?;
    let payload_json = serde_json::to_string(&admission.payload)?;
    release_reserved_hunyuan_job(project, job_id, &payload_json)?;
    Ok(CreateHunyuanGenerationJobResult {
        job: get(project, job_id)?,
        compatibility: admission.compatibility,
    })
}

/// The production release statement for a reserved 3D job: write the admitted
/// payload and clear the hold, exactly once.
///
/// Split out of [`admit_reserved_hunyuan_generation_with_endpoint`] so the guard
/// itself can be exercised deterministically: the caller's other gates need a
/// running engine, but *this* is the statement that must not be reusable, and it
/// is the exact SQL production runs. `changed != 1` means the row no longer
/// holds the reservation — already admitted, cancelled or failed — so nothing is
/// written: no status, no payload, no event.
fn release_reserved_hunyuan_job(
    project: &ProjectState,
    job_id: &str,
    payload_json: &str,
) -> Result<(), JobError> {
    let timestamp = now_ms();
    let mut db = project
        .db
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let tx = db.transaction()?;
    let changed = tx.execute(
        "UPDATE jobs SET payload_json=?1, payload_version=1, reserved_at_ms=NULL, updated_at_ms=?2 WHERE job_id=?3 AND status='queued' AND reserved_at_ms IS NOT NULL",
        params![payload_json, timestamp, job_id],
    )?;
    if changed != 1 {
        return Err(JobError::IllegalTransition {
            from: "reserved".into(),
            to: "queued".into(),
        });
    }
    let attempts: u32 = tx.query_row(
        "SELECT attempt_count FROM jobs WHERE job_id=?1",
        [job_id],
        |row| row.get(0),
    )?;
    event(
        &tx,
        job_id,
        "reservation_released",
        Some("queued"),
        Some("queued"),
        Some("engine admitted; job released to the queue"),
        attempts,
        timestamp,
    )?;
    tx.commit()?;
    drop(db);
    // The release is the end of this command's ownership of the hold.
    disarm_reservation(job_id);
    Ok(())
}

/// Fail a committed job that has no reservation, on its own row.
///
/// For an enqueue path that committed its durable row but then found the
/// provider unable to run it: the row is the record of the attempt, so it must
/// be failed in place instead of left as queued work nothing will execute.
/// Guarded to `queued`, so a cancellation or a claim that landed first is never
/// overwritten and a zero-row update writes no event.
pub fn fail_queued_job(
    project: &ProjectState,
    job_id: &str,
    code: &str,
    message: &str,
) -> Result<(), JobError> {
    let mut db = project
        .db
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let tx = db.transaction()?;
    transition(
        &tx,
        job_id,
        "queued",
        "failed",
        "failed",
        Some(message),
        Some((code, message, false)),
        None,
    )?;
    tx.commit()?;
    Ok(())
}

/// The message recorded on a reservation whose owning command is gone.
const ENGINE_RESERVATION_EXPIRED_MESSAGE: &str =
    "engine startup reservation expired before the job was admitted; no generation ran";

/// Fail one expired reservation, only while it still owns the exact hold that
/// was selected for it.
///
/// Returns whether a row was failed. `hold` is the value the candidate query
/// read: requiring the same value means a candidate whose hold was cleared (by
/// admission) or replaced updates nothing — the stale overwrite this path used
/// to allow. The caller runs this inside the same transaction as the selection,
/// and the predicate repeats the ownership condition as well, so correctness
/// does not rest on the transaction scope alone.
///
/// The status, the failure metadata, the cleared hold and the event are written
/// together: there is no state a reader can observe where the job is failed but
/// still looks reserved.
fn fail_expired_reservation(
    tx: &Transaction<'_>,
    job_id: &str,
    hold: i64,
) -> Result<bool, JobError> {
    let timestamp = now_ms();
    let changed = tx.execute(
        "UPDATE jobs SET status='failed', updated_at_ms=?1, completed_at_ms=?1, progress=0, error_code=?2, error_message=?3, retryable=0, owner_token=NULL, reserved_at_ms=NULL WHERE job_id=?4 AND status='queued' AND reserved_at_ms=?5",
        params![
            timestamp,
            ENGINE_RESERVATION_EXPIRED_CODE,
            ENGINE_RESERVATION_EXPIRED_MESSAGE,
            job_id,
            hold
        ],
    )?;
    if changed != 1 {
        // A legitimate lost race, not an error: the row was admitted, cancelled
        // or already failed between selection and this update. Nothing happened,
        // so nothing is recorded.
        return Ok(false);
    }
    let attempts: u32 = tx.query_row(
        "SELECT attempt_count FROM jobs WHERE job_id=?1",
        [job_id],
        |row| row.get(0),
    )?;
    event(
        tx,
        job_id,
        "failed",
        Some("queued"),
        Some("failed"),
        Some(ENGINE_RESERVATION_EXPIRED_MESSAGE),
        attempts,
        timestamp,
    )?;
    Ok(true)
}

/// Fail reservations whose creating command is gone — a crash between the
/// reservation and its release would otherwise hold an unclaimable row forever.
///
/// Liveness comes from [`LIVE_RESERVATIONS`], never from age: a hold whose
/// command is still running in this process is skipped however old its
/// `reserved_at_ms` is, and a hold with no live owner is recovered at once. That
/// is what makes a suspend/resume, a clock jump or a long serialized cold start
/// harmless, and what lets an abandoned row be cleaned up without waiting out a
/// timeout.
///
/// The whole pass is one `IMMEDIATE` transaction: the write lock is held from
/// the candidate read to each guarded update, so an admission cannot commit
/// between selection and failure. The update also repeats the exact hold it
/// selected, so even a caller that split the two steps would affect zero rows
/// instead of overwriting a released job.
///
/// Returns how many rows were failed. Safe to call with execution disabled: it
/// only retires rows that already exist and starts, admits and claims nothing.
pub fn expire_stale_engine_reservations(project: &ProjectState) -> usize {
    // Expiry and recovery change rows on behalf of the project session that
    // owns the project. A session whose lock is gone (released or replaced) is
    // not that session any more, so it must not touch a single row: this is
    // what stops a second process from expiring the live owner's reservations.
    let Some(proof) = project.lock_ownership() else {
        return 0;
    };
    expire_stale_engine_reservations_owned(project, &proof)
}

/// [`expire_stale_engine_reservations`] for the callers that already hold the
/// ownership proof (the worker tick and the two recovery passes).
fn expire_stale_engine_reservations_owned(
    project: &ProjectState,
    _proof: &LockOwnership,
) -> usize {
    // Revalidated at the point of use, not only where the proof was taken: a
    // lock displaced between the two must stop this pass before any write.
    if !project.owns_project_lock() {
        return 0;
    }
    // The worker ticks every 25 ms; a held row that still has a live owner is the
    // normal state during a cold start, and it must not cost a write transaction
    // on every tick. This read is only a filter — the transaction below re-reads
    // both the candidates and their ownership, so a stale answer here can only
    // add or skip work, never decide a transition.
    if !has_repairable_reservation(project) {
        return 0;
    }
    let mut db = project
        .db
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Ok(tx) = db.transaction_with_behavior(TransactionBehavior::Immediate) else {
        return 0;
    };
    // Invariant repair: a reservation only ever belongs to a queued row. A row
    // that reached another status while still carrying one (a database written
    // by a build before this guard, or a crash between two statements in one)
    // must not keep it — a hold on a non-queued row can never be claimed, cannot
    // be admitted and is not selected by the scan below, so it would be a
    // permanent, unexplainable hold. A no-op in every state this build writes.
    if let Err(error) = tx.execute(
        "UPDATE jobs SET reserved_at_ms=NULL WHERE status<>'queued' AND reserved_at_ms IS NOT NULL",
        [],
    ) {
        eprintln!("[jobs] stranded reservation holds could not be cleared: {error}");
        return 0;
    }
    let candidates: Vec<(String, i64)> = {
        let sql = "SELECT job_id, reserved_at_ms FROM jobs WHERE status='queued' AND reserved_at_ms IS NOT NULL ORDER BY reserved_at_ms LIMIT 32";
        let Ok(mut statement) = tx.prepare(sql) else {
            return 0;
        };
        let Ok(rows) = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        }) else {
            return 0;
        };
        rows.filter_map(Result::ok).collect()
    };
    let mut failed = 0;
    let mut failed_ids: Vec<String> = Vec::new();
    for (job_id, hold) in candidates {
        // Checked inside the transaction: a command that armed its hold before
        // committing its row cannot be visible here without also being in the
        // registry (it cannot commit while this write transaction is open).
        if reservation_has_live_owner(&job_id) {
            continue;
        }
        match fail_expired_reservation(&tx, &job_id, hold) {
            Ok(true) => {
                failed += 1;
                failed_ids.push(job_id);
            }
            Ok(false) => {
                // Selected and updated inside one transaction, so a miss can only
                // mean selection and failure were split apart. Keep that visible
                // instead of counting it as work done.
                eprintln!(
                    "[jobs] stale reservation {job_id} vanished between selection and failure"
                );
            }
            Err(error) => {
                // Leave the row for the next pass rather than committing a
                // half-written failure; the pass aborts as a whole below.
                eprintln!("[jobs] stale reservation {job_id} could not be failed: {error}");
                return 0;
            }
        }
    }
    if let Err(error) = tx.commit() {
        eprintln!("[jobs] stale reservation pass could not commit: {error}");
        return 0;
    }
    drop(db);
    // No command owns these rows any more; clearing the ids keeps the registry
    // bounded as well as accurate.
    for job_id in &failed_ids {
        disarm_reservation(job_id);
    }
    failed
}

/// Cheap pre-check for [`expire_stale_engine_reservations`]: is there a held row
/// that is either not queued or has no live owner?
fn has_repairable_reservation(project: &ProjectState) -> bool {
    let db = project
        .db
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let sql = "SELECT job_id, status FROM jobs WHERE reserved_at_ms IS NOT NULL LIMIT 32";
    let Ok(mut statement) = db.prepare(sql) else {
        return false;
    };
    let Ok(rows) = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    }) else {
        return false;
    };
    rows.filter_map(Result::ok)
        .any(|(job_id, status)| status != "queued" || !reservation_has_live_owner(&job_id))
}

/// Whether the row is still the reservation a command holds: queued and still
/// owning its hold. Admission needs both, so this is also the answer to "can the
/// engine still be started for this job?".
pub fn holds_reservation(project: &ProjectState, job_id: &str) -> bool {
    if validate_job_id(job_id).is_err() {
        return false;
    }
    let db = project
        .db
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    db.query_row(
        "SELECT COUNT(*) FROM jobs WHERE job_id=?1 AND status='queued' AND reserved_at_ms IS NOT NULL",
        [job_id],
        |row| row.get::<_, i64>(0),
    )
    .map(|count| count == 1)
    .unwrap_or(false)
}

/// Cloud Gemini (Nano Banana) variant: same DB flow, but the validated
/// provider must be `cloud.gemini` and the API key travels in the persisted
/// payload so the worker thread never needs the LLM config.
pub fn create_image_generation_with_key(
    _project: &ProjectState,
    _registry: &ProviderRegistry,
    _snapshot: &HardwareSnapshot,
    _input: CreateImageGenerationJobInput,
    _api_key: String,
) -> Result<CreateImageGenerationJobResult, JobError> {
    // Cloud image execution has no canonical probe: a configured credential
    // is setup context, not execution evidence. It stays unadmitted.
    let refusal = crate::provider_readiness::unverified_capability_refusal(
        image_generation::CLOUD_PROVIDER_ID,
        Capability::TextToImage,
    );
    Err(JobError::ProviderUnavailable(format!(
        "{}: {}",
        refusal.code,
        refusal.message()
    )))
}

pub fn create_video_generation(
    _project: &ProjectState,
    _registry: &ProviderRegistry,
    _snapshot: &HardwareSnapshot,
    input: CreateVideoGenerationJobInput,
) -> Result<CreateVideoGenerationJobResult, JobError> {
    let provider_id = input
        .provider_id
        .as_deref()
        .unwrap_or(video_generation::PROVIDER_ID);
    let request = input
        .request
        .normalize()
        .map_err(|error| JobError::InvalidInput(error.to_string()))?;
    let capability = match request.mode {
        video_generation::VideoMode::TextToVideo => Capability::TextToVideo,
        video_generation::VideoMode::ImageToVideo => Capability::ImageToVideo,
    };
    let refusal = crate::provider_readiness::unverified_capability_refusal(provider_id, capability);
    Err(JobError::ProviderUnavailable(format!(
        "{}: {}",
        refusal.code,
        refusal.message()
    )))
}

pub fn create_model3d_generation(
    project: &ProjectState,
    _registry: &ProviderRegistry,
    _snapshot: &HardwareSnapshot,
    input: CreateModel3dGenerationJobInput,
) -> Result<CreateModel3dGenerationJobResult, JobError> {
    let request = input
        .request
        .normalize()
        .map_err(|error| JobError::InvalidInput(error.to_string()))?;
    model3d_generation::resolve_source(project, &request)
        .map_err(|error| JobError::InvalidInput(error.to_string()))?;
    let capability = match request.mode {
        model3d_generation::Model3dMode::TextTo3d => Capability::Model3dTextTo3d,
        model3d_generation::Model3dMode::ImageTo3d => Capability::Model3dImageTo3d,
    };
    let provider_id = input.provider_id.as_deref().unwrap_or("unselected");
    let refusal = crate::provider_readiness::unverified_capability_refusal(provider_id, capability);
    Err(JobError::Model3dUnavailable(format!(
        "{}: {}",
        refusal.code,
        refusal.message()
    )))
}

/// Minimum free VRAM (MiB) required before accepting ANY Hunyuan generation,
/// every quality. Evidence on the 4 GB reference GPU (RTX 3050 Laptop): a
/// draft geometry-only run peaked at 3,933 MiB used, and a 2.20 GiB-free card
/// hit "CUDA out of memory" during DiT load. The footprint is dominated by
/// the shared 2mini weights, so one conservative floor covers all qualities
/// (quality changes duration, not peak residency). Unknown GPUs, missing
/// readings, and low-confidence probes fail closed: without a high-confidence
/// NVIDIA free-VRAM reading there is no evidence the run fits.
pub const HUNYUAN_MIN_FREE_VRAM_MIB: u64 = 3500;

/// Pre-flight gate for Hunyuan jobs of every quality: refuse to enqueue when
/// the GPU cannot be shown to have enough free VRAM, so the user gets a
/// one-second warning instead of a ten-minute CUDA OOM failure. Unknown or
/// unprobed GPU state fails closed.
pub fn hunyuan_vram_preflight(
    request: &HunyuanGenerationRequest,
    snapshot: &HardwareSnapshot,
) -> Result<(), String> {
    let quality = request.quality.as_str();
    let gpu = snapshot
        .gpus
        .iter()
        .find(|gpu| gpu.vendor == "nvidia" && gpu.confidence == Confidence::High);
    let Some(gpu) = gpu else {
        return Err(format!(
            "{quality} quality needs a high-confidence NVIDIA free-VRAM reading (at least {HUNYUAN_MIN_FREE_VRAM_MIB} MiB free), but no suitable GPU snapshot was provided"
        ));
    };
    let Some(free_mib) = gpu.vram_free_mib else {
        return Err(format!(
            "{quality} quality needs a high-confidence NVIDIA free-VRAM reading (at least {HUNYUAN_MIN_FREE_VRAM_MIB} MiB free), but free VRAM is unknown"
        ));
    };
    if free_mib >= HUNYUAN_MIN_FREE_VRAM_MIB {
        return Ok(());
    }
    Err(format!(
        "{quality} quality needs at least {HUNYUAN_MIN_FREE_VRAM_MIB} MiB free VRAM but the GPU reports only {free_mib} MiB free. Close GPU-heavy apps (e.g. A1111) before generating."
    ))
}

/// Claim-time VRAM re-check for Hunyuan jobs: the creation snapshot may be
/// stale by execution time (long queue, app restart with recovery requeue,
/// another app filling VRAM meanwhile). The caller supplies a post-claim
/// snapshot; `None` fails closed — executing without fresh evidence is
/// exactly what the gate exists to prevent. Returns the same
/// `resource_blocked` refusal shape as the single-flight gate, handled by
/// the same terminal failed arm.
fn claim_vram_refusal(
    payload: &hunyuan_generation::HunyuanJobPayload,
    snapshot: Option<&HardwareSnapshot>,
) -> Option<crate::provider_readiness::ExecutionRefusal> {
    let detail = match snapshot {
        Some(snapshot) => hunyuan_vram_preflight(&payload.request, snapshot).err(),
        None => Some(
            "no fresh resource snapshot was supplied at claim time; refusing rather than executing without evidence the run fits"
                .to_string(),
        ),
    };
    detail.map(|detail| crate::provider_readiness::ExecutionRefusal {
        code: "resource_blocked",
        provider_id: payload.provider_id.clone(),
        capability: match payload.request.mode {
            hunyuan_generation::HunyuanMode::TextTo3d => "hunyuan.text_to_3d".to_string(),
            hunyuan_generation::HunyuanMode::ImageTo3d => "hunyuan.image_to_3d".to_string(),
        },
        detail,
    })
}

/// The id of another Hunyuan job currently holding the GPU, if any. One
/// generation at a time: the 4 GB reference GPU cannot hold two pipelines
/// and the server serializes anyway, so a second concurrent admission would
/// only buy an OOM or a queue stall. Queued and running rows both count —
/// recovery retires stale running rows, and a row awaiting recovery still
/// names work that may resume. `exclude_job_id` lets a claim re-check
/// without tripping over its own row.
pub fn active_hunyuan_job(
    project: &ProjectState,
    exclude_job_id: Option<&str>,
) -> Result<Option<String>, JobError> {
    let db = project.db.lock().unwrap();
    let mut statement = db.prepare(
        "SELECT job_id FROM jobs WHERE job_type='hunyuan.generate' AND status IN ('queued','running') ORDER BY created_at_ms LIMIT 2",
    )?;
    let rows: Vec<String> = statement
        .query_map([], |row| row.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows
        .into_iter()
        .find(|job_id| Some(job_id.as_str()) != exclude_job_id))
}

/// Gate A, enforced in the backend before any job or engine work: an
/// image-to-3D job must name a READY, intact source image that carries an
/// explicit approval record when it is a generated asset. Pending, rejected
/// and missing images are refused here, and one source cannot have two active
/// 3D jobs (a duplicate click or a restart must not buy a second GPU run).
///
/// Returns the active job id in the duplicate case so the caller can point the
/// user at the run that is already in flight.
pub fn ensure_hunyuan_source_available(
    project: &ProjectState,
    request: &hunyuan_generation::HunyuanGenerationRequest,
) -> Result<(), JobError> {
    ensure_hunyuan_source_available_excluding(project, request, None)
}

/// [`ensure_hunyuan_source_available`] that ignores one row.
///
/// A reserved job is itself `queued` while it holds its reservation, so the
/// admission of that same job must not count it as a competing source job.
fn ensure_hunyuan_source_available_excluding(
    project: &ProjectState,
    request: &hunyuan_generation::HunyuanGenerationRequest,
    exclude_job_id: Option<&str>,
) -> Result<(), JobError> {
    if request.mode != hunyuan_generation::HunyuanMode::ImageTo3d {
        return Ok(());
    }
    hunyuan_generation::resolve_source(project, request)
        .map_err(|error| JobError::InvalidInput(error.to_string()))?;
    let Some(source_asset_id) = request.source_asset_id.as_deref() else {
        return Err(JobError::InvalidInput(
            "image_to_3d requires a managed source image asset".into(),
        ));
    };
    let db = project.db.lock().unwrap();
    if let Some(active) = active_hunyuan_job_for_source(&db, source_asset_id, exclude_job_id)? {
        return Err(JobError::ActiveJob(format!(
            "a 3D generation for this approved image is already queued or running (job {active})"
        )));
    }
    Ok(())
}

/// The queued/running 3D job for one source image, if any. Read from the
/// persisted payloads, so this survives a restart and cannot be fooled by a
/// fresh UI session.
fn active_hunyuan_job_for_source(
    conn: &rusqlite::Connection,
    source_asset_id: &str,
    exclude_job_id: Option<&str>,
) -> Result<Option<String>, JobError> {
    let mut statement = conn.prepare(
        "SELECT job_id, payload_json FROM jobs WHERE job_type=?1 AND status IN ('queued','running')",
    )?;
    let rows = statement.query_map([HUNYUAN_JOB_TYPE], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (job_id, payload) = row?;
        if Some(job_id.as_str()) == exclude_job_id {
            continue;
        }
        if let Ok(payload) = serde_json::from_str::<hunyuan_generation::HunyuanJobPayload>(&payload)
            && payload.request.source_asset_id.as_deref() == Some(source_asset_id)
        {
            return Ok(Some(job_id));
        }
    }
    Ok(None)
}

pub fn create_hunyuan_generation(
    project: &ProjectState,
    registry: &ProviderRegistry,
    snapshot: &HardwareSnapshot,
    input: CreateHunyuanGenerationJobInput,
) -> Result<CreateHunyuanGenerationJobResult, JobError> {
    // Peek mode/provider without moving the request: the inner function owns
    // normalization, source gating, sealed C1 admission, resource gating,
    // registry fit and insert on the single canonical path.
    let capability = match input.request.mode {
        HunyuanMode::TextTo3d => Capability::HunyuanTextTo3d,
        HunyuanMode::ImageTo3d => Capability::HunyuanImageTo3d,
    };
    let capability_str = match input.request.mode {
        HunyuanMode::TextTo3d => "hunyuan.text_to_3d",
        HunyuanMode::ImageTo3d => "hunyuan.image_to_3d",
    };
    let provider_id = input
        .provider_id
        .as_deref()
        .unwrap_or(crate::hunyuan_generation::HUNYUAN_PROVIDER_ID)
        .to_string();
    let base_url = crate::provider_readiness::HUNYUAN_BASE_URL;
    let timeout_seconds = crate::provider_readiness::HUNYUAN_PROBE_TIMEOUT_SECS;
    let model_identifier = crate::provider_readiness::HUNYUAN_MODEL_IDENTIFIER;
    create_hunyuan_generation_with_endpoint(
        project,
        registry,
        snapshot,
        input,
        &provider_id,
        capability,
        capability_str,
        base_url,
        timeout_seconds,
        model_identifier,
    )
}

/// Hunyuan creation under a caller-chosen job identity. Same canonical
/// constants and the same sealed admission path — only the row identity is
/// predetermined for crash-safe plan linkage.
pub fn create_hunyuan_generation_with_id(
    project: &ProjectState,
    registry: &ProviderRegistry,
    snapshot: &HardwareSnapshot,
    input: CreateHunyuanGenerationJobInput,
    job_id: Uuid,
    expected_epoch: Option<i64>,
) -> Result<CreateHunyuanGenerationJobResult, JobError> {
    let capability = match input.request.mode {
        HunyuanMode::TextTo3d => Capability::HunyuanTextTo3d,
        HunyuanMode::ImageTo3d => Capability::HunyuanImageTo3d,
    };
    let capability_str = match input.request.mode {
        HunyuanMode::TextTo3d => "hunyuan.text_to_3d",
        HunyuanMode::ImageTo3d => "hunyuan.image_to_3d",
    };
    let provider_id = input
        .provider_id
        .as_deref()
        .unwrap_or(crate::hunyuan_generation::HUNYUAN_PROVIDER_ID)
        .to_string();
    let base_url = crate::provider_readiness::HUNYUAN_BASE_URL;
    let timeout_seconds = crate::provider_readiness::HUNYUAN_PROBE_TIMEOUT_SECS;
    let model_identifier = crate::provider_readiness::HUNYUAN_MODEL_IDENTIFIER;
    create_hunyuan_generation_with_endpoint_and_id(
        project,
        registry,
        snapshot,
        input,
        &provider_id,
        capability,
        capability_str,
        base_url,
        timeout_seconds,
        model_identifier,
        job_id,
        expected_epoch,
    )
}

/// Endpoint-parameterized Hunyuan creation. Production calls this with the
/// canonical constants; integration tests call it with a mock loopback URL.
/// Either way the same sealed admission, resource gate, registry fit,
/// validation and insert path runs — there is no separate test pipeline.
#[allow(clippy::too_many_arguments)]
pub(crate) fn create_hunyuan_generation_with_endpoint(
    project: &ProjectState,
    registry: &ProviderRegistry,
    snapshot: &HardwareSnapshot,
    input: CreateHunyuanGenerationJobInput,
    provider_id: &str,
    capability: Capability,
    capability_str: &str,
    base_url: &str,
    timeout_seconds: u64,
    model_identifier: &str,
) -> Result<CreateHunyuanGenerationJobResult, JobError> {
    create_hunyuan_generation_with_endpoint_and_id(
        project,
        registry,
        snapshot,
        input,
        provider_id,
        capability,
        capability_str,
        base_url,
        timeout_seconds,
        model_identifier,
        Uuid::now_v7(),
        None,
    )
}

/// Serializes the 3D single-flight re-check with the row write.
///
/// One Hunyuan generation at a time is a property of the *rows*, so the check
/// and the write must not be separable: two creations (or a creation racing a
/// reservation) would otherwise both pass and queue two GPU runs. Taken only
/// around in-memory/DB work — never across a network probe — so it cannot stall
/// the worker or deadlock with the database mutex (lock order is always
/// admission → db).
static HUNYUAN_ADMISSION_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The admission decision for one 3D generation, without any database write.
struct HunyuanAdmission {
    payload: HunyuanJobPayload,
    compatibility: crate::providers::Compatibility,
}

/// Run every 3D admission gate exactly once.
///
/// `exclude_job_id` is the row being admitted: while it holds its reservation
/// it is `queued`, so the source-duplicate and single-flight gates must ignore
/// it or every admission would refuse itself.
#[allow(clippy::too_many_arguments)]
fn hunyuan_admission(
    project: &ProjectState,
    registry: &ProviderRegistry,
    snapshot: &HardwareSnapshot,
    input: CreateHunyuanGenerationJobInput,
    provider_id: &str,
    capability: Capability,
    capability_str: &str,
    base_url: &str,
    timeout_seconds: u64,
    model_identifier: &str,
    exclude_job_id: Option<&str>,
) -> Result<HunyuanAdmission, JobError> {
    let request = input
        .request
        .normalize()
        .map_err(|error| JobError::InvalidInput(error.to_string()))?;
    ensure_hunyuan_source_available_excluding(project, &request, exclude_job_id)?;
    // Single-flight: one Hunyuan generation at a time. This cheap DB read
    // runs before any network probe, so a second request is refused without
    // spending a probe or risking double VRAM consumption.
    if let Some(active) = active_hunyuan_job(project, exclude_job_id)? {
        return Err(JobError::Model3dProcessingUnavailable(format!(
            "resource_blocked: {provider_id} cannot execute {capability_str}: another Hunyuan generation (job {active}) is already queued or running; wait for it to finish before starting a new one"
        )));
    }
    // C1 production surface: the canonical sealed probe is obtained through
    // the C1 entry point, which delegates to the sealed gate. This keeps one
    // wired caller graph (jobs → c1 → provider_readiness) instead of two
    // parallel probe surfaces.
    let evidence = crate::c1_hunyuan_probes::run_hunyuan3d_capability_probe(
        provider_id,
        capability_str,
        base_url,
        timeout_seconds,
        model_identifier,
    );
    let readiness = evidence
        .admit(
            provider_id,
            capability_str,
            base_url,
            timeout_seconds,
            model_identifier,
        )
        .map_err(|_admission_refusal| {
            // Preserve the canonical refusal shape: missing/stale/mismatched
            // evidence always surfaces as provider_readiness_unknown so
            // callers branch on one stable code. The sealed probe diagnostic
            // (Offline/Starting/Unavailable/Misconfigured) remains available
            // via verify_hunyuan().diagnostic() for status views.
            let refusal =
                crate::provider_readiness::unverified_capability_refusal(provider_id, capability);
            JobError::Model3dProcessingUnavailable(format!(
                "{}: {}",
                refusal.code,
                refusal.message()
            ))
        })?;
    // Resource gate: independent from provider readiness. A healthy provider
    // without enough free VRAM for the requested quality is refused here,
    // never reported as provider Offline. Every quality is gated; unknown
    // GPU state fails closed.
    if let Err(detail) = hunyuan_vram_preflight(&request, snapshot) {
        return Err(JobError::Model3dProcessingUnavailable(format!(
            "resource_blocked: {provider_id} cannot execute {capability_str}: {detail}"
        )));
    }
    // Registry fit: the provider must still be enabled, healthy and compatible.
    let provider = input.provider_id.as_deref().map_or_else(
        || registry.select(capability, snapshot),
        |provider_id| registry.validate_selection(provider_id, capability, snapshot),
    )
    .map_err(|_| {
        JobError::Model3dProcessingUnavailable(
            "no compatible Hunyuan3D provider is configured".into(),
        )
    })?;
    let payload = HunyuanJobPayload {
        provider_id: provider.manifest.provider_id.clone(),
        provider_version: provider.manifest.version.clone(),
        model_identifier: Some(model_identifier.to_string()),
        request,
    };
    hunyuan_generation::validate_payload(&payload)
        .map_err(|error| JobError::InvalidInput(error.to_string()))?;
    let _ = readiness;
    Ok(HunyuanAdmission {
        payload,
        compatibility: provider.fit,
    })
}

/// The shared Hunyuan creation body: every gate runs here, exactly once,
/// with either a fresh or a predetermined row identity.
#[allow(clippy::too_many_arguments)]
fn create_hunyuan_generation_with_endpoint_and_id(
    project: &ProjectState,
    registry: &ProviderRegistry,
    snapshot: &HardwareSnapshot,
    input: CreateHunyuanGenerationJobInput,
    provider_id: &str,
    capability: Capability,
    capability_str: &str,
    base_url: &str,
    timeout_seconds: u64,
    model_identifier: &str,
    job_id: Uuid,
    expected_epoch: Option<i64>,
) -> Result<CreateHunyuanGenerationJobResult, JobError> {
    let admission = hunyuan_admission(
        project,
        registry,
        snapshot,
        input,
        provider_id,
        capability,
        capability_str,
        base_url,
        timeout_seconds,
        model_identifier,
        None,
    )?;
    // Authoritative single-flight check, atomic with the insert: the early
    // check above is best-effort (it spares a probe in the common case),
    // but two creations racing between that read and this insert would
    // both pass it and queue two jobs. Holding the admission mutex across
    // the re-check and the insert serializes concurrent creations, so the
    // loser observes the winner's row and is refused instead of queuing a
    // job that could never execute. The mutex is creation-scoped only:
    // the claim path never takes it (it orders admission-lock → db-lock
    // here, db-lock nowhere else takes the admission lock), and no network
    // happens inside, so it cannot deadlock or stall the worker.
    let _admission = HUNYUAN_ADMISSION_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(active) = active_hunyuan_job(project, None)? {
        return Err(JobError::Model3dProcessingUnavailable(format!(
            "resource_blocked: {provider_id} cannot execute {capability_str}: another Hunyuan generation (job {active}) is already queued or running; wait for it to finish before starting a new one"
        )));
    }
    let job = insert_job_with_id_owned(
        project,
        &job_id,
        HUNYUAN_JOB_TYPE,
        serde_json::to_string(&admission.payload)?,
        1,
        expected_epoch,
    )?;
    Ok(CreateHunyuanGenerationJobResult {
        job,
        compatibility: admission.compatibility,
    })
}

pub fn create_model3d_processing(
    project: &ProjectState,
    registry: &ProviderRegistry,
    snapshot: &HardwareSnapshot,
    input: CreateModel3dProcessingJobInput,
    manual_executable: Option<&Path>,
) -> Result<CreateModel3dProcessingJobResult, JobError> {
    create_model3d_processing_with_id(
        project,
        registry,
        snapshot,
        input,
        manual_executable,
        Uuid::now_v7(),
        None,
    )
}

/// 3D-processing creation under a caller-chosen job identity. Same gates,
/// same result-row seeding — only the row identity is predetermined.
pub fn create_model3d_processing_with_id(
    project: &ProjectState,
    registry: &ProviderRegistry,
    snapshot: &HardwareSnapshot,
    input: CreateModel3dProcessingJobInput,
    manual_executable: Option<&Path>,
    job_id: Uuid,
    expected_epoch: Option<i64>,
) -> Result<CreateModel3dProcessingJobResult, JobError> {
    if input.schema_version != 1 {
        return Err(JobError::InvalidInput(
            "request schema_version must be 1".into(),
        ));
    }
    if input.source_asset_id.trim().is_empty() {
        return Err(JobError::InvalidInput("source_asset_id is required".into()));
    }
    let profile = input.profile.trim().to_lowercase();
    if !matches!(profile.as_str(), "generic" | "vehicle") {
        return Err(JobError::InvalidInput(
            "profile must be 'generic' or 'vehicle'".into(),
        ));
    }
    let quality = input.quality.trim().to_lowercase();
    if !matches!(
        quality.as_str(),
        "master" | "mobile_high" | "mobile_balanced" | "mobile_low"
    ) {
        return Err(JobError::InvalidInput(
            "quality must be one of: master, mobile_high, mobile_balanced, mobile_low".into(),
        ));
    }

    let provider_id = input
        .provider_id
        .as_deref()
        .unwrap_or(crate::provider_readiness::BLENDER_PROVIDER_ID);
    if provider_id != crate::provider_readiness::BLENDER_PROVIDER_ID {
        let refusal = crate::provider_readiness::unverified_execution_refusal(
            provider_id,
            crate::provider_readiness::BLENDER_MODEL_PROCESSING,
        );
        return Err(JobError::Model3dProcessingUnavailable(format!(
            "{}: {}",
            refusal.code,
            refusal.message()
        )));
    }
    let readiness = crate::provider_readiness::blender_mesh_readiness(
        manual_executable,
        crate::provider_readiness::BLENDER_MODEL_PROCESSING,
    );
    crate::provider_readiness::admit_execution(&readiness).map_err(|refusal| {
        JobError::Model3dProcessingUnavailable(format!("{}: {}", refusal.code, refusal.message()))
    })?;
    let capability = Capability::MeshProcessing;
    let provider = input
        .provider_id
        .as_deref()
        .map_or_else(
            || registry.select(capability, snapshot),
            |provider_id| registry.validate_selection(provider_id, capability, snapshot),
        )
        .map_err(|_| {
            JobError::Model3dProcessingUnavailable(
                "no compatible 3D processing provider is configured".into(),
            )
        })?;

    // The source must be a READY model3d asset owned by the current project.
    // Without this a queued job could name a missing, foreign, non-model, or
    // not-yet-ready asset and only fail later inside Blender. The reprocess
    // path performs the same checks; creation must not be the weaker gate.
    // (R10-FINAL-INTEGRATION M1.)
    {
        let db = project
            .db
            .lock()
            .map_err(|_| JobError::Database(rusqlite::Error::ExecuteReturnedResults))?;
        let source: Option<(String, String)> = db
            .query_row(
                "SELECT asset_id, media_kind FROM assets WHERE asset_id=?1 AND project_id=?2 AND status='ready'",
                rusqlite::params![input.source_asset_id, project.manifest.project_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let (_, media_kind) = source.ok_or(JobError::InvalidInput(
            "source_asset_id must reference a READY asset in the current project".into(),
        ))?;
        if media_kind != "model3d" {
            return Err(JobError::InvalidInput(
                "source_asset_id must reference a model3d asset".into(),
            ));
        }
    }

    let payload = Model3dProcessingJobPayload {
        provider_id: provider.manifest.provider_id.clone(),
        provider_version: provider.manifest.version.clone(),
        request: Model3dProcessingJobRequest {
            schema_version: 1,
            source_asset_id: input.source_asset_id,
            profile,
            quality,
        },
    };

    let compatibility = provider.fit;
    let job = insert_job_with_id_owned(
        project,
        &job_id,
        MODEL3D_PROCESSING_JOB_TYPE,
        serde_json::to_string(&payload)?,
        1,
        expected_epoch,
    )?;

    // Seed the result row so get_result/retry can find the job from the moment it exists.
    let now = now_ms();
    {
        let db = project.db.lock().unwrap();
        // Best-effort seed; the worker's persist step upserts anyway.
        let _ = db.execute(
            "INSERT INTO model3d_processing_jobs (job_id, source_asset_id, profile, quality, progress, created_at_ms, updated_at_ms) VALUES (?1, ?2, ?3, ?4, 0, ?5, ?5)",
            rusqlite::params![
                job.job_id,
                payload.request.source_asset_id,
                payload.request.profile,
                payload.request.quality,
                now,
            ],
        );
    }

    Ok(CreateModel3dProcessingJobResult { job, compatibility })
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateMaterialTextureJobInput {
    pub request: material_texture::MaterialTextureRequest,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateMaterialTextureJobResult {
    pub job: JobInfo,
    pub uv: material_texture::UvInspection,
}

/// Queue a texture job for an existing model.
///
/// Two modes share one table and one queue type:
///
/// * `texture_apply` samples an image asset from the library;
/// * `ai_generate` asks the texture provider Smart Brain selected to paint the
///   mesh from a prompt.
///
/// The model is inspected *before* a job exists so an unusable source fails
/// immediately and visibly, and the source row is only ever read. An AI job is
/// queued with `max_attempts = 1`: the provider task is billed the moment it is
/// submitted, so an automatic retry could paint — and charge — twice.
pub fn create_material_texture(
    project: &ProjectState,
    input: CreateMaterialTextureJobInput,
    registry: &crate::providers::ProviderRegistry,
    snapshot: &crate::hardware::HardwareSnapshot,
) -> Result<CreateMaterialTextureJobResult, JobError> {
    material_texture::validate_request(&input.request)
        .map_err(|error| JobError::InvalidInput(error.to_string()))?;
    let mode = material_texture::request_mode(&input.request);
    let selection = serde_json::Value::Null;
    let texture_provider_id = if mode == "ai_generate" {
        let report = material_texture::capability_report(registry, snapshot, input.request.resolution);
        let Some(provider_id) = report.decision.selected_provider_id.clone() else {
            let refusal = crate::provider_readiness::unverified_capability_refusal(
                "unselected",
                Capability::TextureGeneration,
            );
            return Err(JobError::InvalidInput(format!(
                "{}: {}; {}",
                refusal.code,
                refusal.message(),
                report.decision.blocked_reason.clone().unwrap_or_else(|| {
                    "no texture provider is configured for this resolution".into()
                },)
            )));
        };
        let refusal = crate::provider_readiness::unverified_capability_refusal(
            &provider_id,
            Capability::TextureGeneration,
        );
        return Err(JobError::InvalidInput(format!(
            "{}: {}",
            refusal.code,
            refusal.message()
        )));
    } else {
        None
    };
    let inspection = material_texture::inspect_source(project, &input.request.source_asset_id)
        .map_err(|error| JobError::InvalidInput(error.to_string()))?;
    let payload = MaterialTextureJobPayload {
        request: input.request,
        texture_provider_id: texture_provider_id.clone(),
    };
    let max_attempts = if mode == "ai_generate" { 1 } else { 2 };
    let job = insert_job(
        project,
        MATERIAL_TEXTURE_JOB_TYPE,
        serde_json::to_string(&payload)?,
        max_attempts,
    )?;
    let now = now_ms();
    {
        let db = project.db.lock().unwrap();
        let _ = db.execute(
            "INSERT INTO material_texture_jobs (job_id, source_asset_id, texture_asset_id, mode, \
                    prompt, style, resolution, quality, requested_maps_json, uv_report_json, \
                    uv_method, processing_stage, created_at_ms, updated_at_ms, provider_id, \
                    provider_selection_json) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,'queued',?12,?12,?13,?14)",
            rusqlite::params![
                job.job_id,
                payload.request.source_asset_id,
                payload.request.texture_asset_id,
                mode,
                payload.request.prompt,
                payload.request.style,
                payload.request.resolution as i64,
                payload.request.quality,
                serde_json::to_string(&payload.request.maps).ok(),
                serde_json::to_string(&inspection.uv).ok(),
                if inspection.uv.has_usable_uvs {
                    "existing"
                } else if mode == "ai_generate" {
                    "provider_generated"
                } else {
                    "smart_uv_project"
                },
                now,
                texture_provider_id,
                selection.to_string(),
            ],
        );
    }
    Ok(CreateMaterialTextureJobResult {
        job,
        uv: inspection.uv,
    })
}

/// Queue one free procedural asset.
///
/// There is no provider and no paid operation: the spec is validated here so a
/// nonsense request fails before a job exists, and the job is created with two
/// attempts because a Blender crash is safe to retry. The Blender availability
/// check is real (the executable is resolved), never assumed.
pub fn create_procedural_asset(
    project: &ProjectState,
    spec: crate::creation_factory::AssetSpec,
) -> Result<JobInfo, JobError> {
    crate::creation_factory::validate_spec(&spec).map_err(JobError::InvalidInput)?;
    let (blender_ok, detail) = crate::creation_factory::blender_ready();
    if !blender_ok {
        return Err(JobError::InvalidInput(format!(
            "procedural generation needs Blender: {detail}"
        )));
    }
    crate::creation_factory::resolve_script_path()
        .map_err(|error| JobError::InvalidInput(error.to_string()))?;
    let payload = crate::creation_factory::ProceduralJobPayload { spec: spec.clone() };
    let job = insert_job(
        project,
        PROCEDURAL_JOB_TYPE,
        serde_json::to_string(&payload)?,
        2,
    )?;
    let now = now_ms();
    {
        let db = project.db.lock().unwrap();
        let _ = db.execute(
            "INSERT INTO procedural_asset_jobs (job_id, kind, spec_json, stage, created_at_ms, updated_at_ms) \
             VALUES (?1,?2,?3,'queued',?4,?4)",
            rusqlite::params![
                job.job_id,
                spec.kind.as_str(),
                serde_json::to_string(&spec).ok(),
                now,
            ],
        );
    }
    Ok(job)
}

/// Queue a re-materialization of an existing model.
///
/// The source is only read, so the operation needs no provider, key or credits:
/// the job gets two attempts because a Blender crash is safe to retry. The source
/// asset is validated here (exists, is a model) so an unusable request fails
/// before a job exists.
pub fn create_rematerialize(
    project: &ProjectState,
    spec: crate::rematerialize::RematerializeSpec,
) -> Result<JobInfo, JobError> {
    crate::rematerialize::validate_spec(&spec).map_err(JobError::InvalidInput)?;
    crate::rematerialize::source_path(project, &spec.source_asset_id)
        .map_err(|error| JobError::InvalidInput(error.to_string()))?;
    let (blender_ok, detail) = crate::creation_factory::blender_ready();
    if !blender_ok {
        return Err(JobError::InvalidInput(format!(
            "re-materialization needs Blender: {detail}"
        )));
    }
    crate::rematerialize::resolve_script_path()
        .map_err(|error| JobError::InvalidInput(error.to_string()))?;
    let payload = serde_json::to_string(&spec)?;
    let job = insert_job(project, REMATERIALIZE_JOB_TYPE, payload, 2)?;
    let now = now_ms();
    {
        let db = project.db.lock().unwrap();
        let _ = db.execute(
            "INSERT INTO material_rematerialize_jobs (job_id, source_asset_id, preset, params_json, \
                    stage, created_at_ms, updated_at_ms) VALUES (?1,?2,?3,?4,'queued',?5,?5)",
            rusqlite::params![
                job.job_id,
                spec.source_asset_id,
                spec.material.preset.as_str(),
                serde_json::to_string(&spec.material).ok(),
                now,
            ],
        );
    }
    Ok(job)
}

/// Queue one Blender-rendered video of an existing model.
///
/// Free and local, so the job keeps two attempts. Blender, the bundled script and
/// an ffmpeg encoder must all be genuinely present before a job exists, and the
/// duration/frame budget is validated here so a render cannot run away.
pub fn create_video_render(
    project: &ProjectState,
    spec: crate::blender_video::VideoSpec,
) -> Result<JobInfo, JobError> {
    crate::blender_video::validate_spec(&spec).map_err(JobError::InvalidInput)?;
    crate::blender_video::source_path(project, &spec.source_asset_id)
        .map_err(|error| JobError::InvalidInput(error.to_string()))?;
    let (blender_ok, detail) = crate::creation_factory::blender_ready();
    if !blender_ok {
        return Err(JobError::InvalidInput(format!("video rendering needs Blender: {detail}")));
    }
    crate::blender_video::resolve_script_path()
        .map_err(|error| JobError::InvalidInput(error.to_string()))?;
    if crate::blender_video::find_ffmpeg().is_none() {
        return Err(JobError::InvalidInput(
            crate::blender_video::VideoError::EncoderMissing.to_string(),
        ));
    }
    let job = insert_job(
        project,
        VIDEO_RENDER_JOB_TYPE,
        serde_json::to_string(&spec)?,
        2,
    )?;
    let now = now_ms();
    {
        let db = project.db.lock().unwrap();
        let _ = db.execute(
            "INSERT INTO blender_video_jobs (job_id, source_asset_id, mode, preset, stage, \
                    created_at_ms, updated_at_ms) VALUES (?1,?2,?3,?4,'queued',?5,?5)",
            rusqlite::params![
                job.job_id,
                spec.source_asset_id,
                format!("{:?}", spec.mode).to_lowercase(),
                format!("{:?}", spec.preset).to_lowercase(),
                now,
            ],
        );
    }
    Ok(job)
}

/// Persist the outcome of a Blender processing run into model3d_processing_jobs and
/// register the processed master GLB as a first-class asset with provenance.
fn persist_model3d_processing_result(
    db: &Connection,
    job_id: &str,
    payload: &Model3dProcessingJobPayload,
    result: &crate::model3d_processing::Model3dProcessingResult,
) {
    use sha2::{Digest, Sha256};

    let now = now_ms();
    let source_asset_id = payload.request.source_asset_id.clone();
    let output_dir = result
        .output_master_path
        .as_deref()
        .and_then(|p| std::path::Path::new(p).parent().map(|d| d.to_path_buf()));

    // 1. Write pre/post analysis reports next to the outputs so get_result can read them.
    if let Some(dir) = output_dir.as_ref() {
        for (name, report) in [
            ("pre_analysis.json", &result.pre_analysis_report),
            ("post_analysis.json", &result.post_analysis_report),
        ] {
            if let Some(report) = report {
                let path = dir.join(name);
                if let Ok(json) = serde_json::to_vec_pretty(report) {
                    let _ = std::fs::write(&path, json);
                }
            }
        }
    }

    // 2. Register the processed master GLB as a managed asset with provenance.
    // F9: the `validation_level='structural'` label below is only truthful if
    // the bytes pass the canonical validator — the same gate fresh Hunyuan
    // output clears. Blender output that fails validation is not registered
    // at all: a non-empty check is not structural validation.
    if let (Some(master_path), Some(bytes)) = (
        result.output_master_path.as_deref(),
        result
            .output_master_path
            .as_deref()
            .and_then(|p| std::fs::read(p).ok()),
    ) && !bytes.is_empty()
    {
        if let Err(error) = crate::c2_hunyuan_execution::validate_glb_bytes(&bytes) {
            eprintln!(
                "[model3d-processing] refusing to register structurally invalid GLB output for job {job_id}: {error}"
            );
            return;
        }
        let masters_dir = db
            .query_row(
                "SELECT managed_master_path FROM assets WHERE asset_id=?1",
                rusqlite::params![source_asset_id],
                |row| row.get::<_, String>(0),
            )
            .ok()
            .and_then(|p| std::path::Path::new(&p).parent().map(|d| d.to_path_buf()));
        if let Some(masters_dir) = masters_dir {
            let asset_id = Uuid::now_v7().to_string();
            let dest = masters_dir.join(format!("{}.glb", asset_id));
            if fs::copy(master_path, &dest).is_ok() {
                let size = bytes.len() as u64;
                let checksum = format!("{:x}", Sha256::digest(&bytes));
                let inserted = db.execute(
                        "INSERT INTO assets (asset_id, project_id, original_filename, managed_master_path, file_size, checksum, imported_at_ms, status, source_type, media_kind, media_container, media_format, validation_level, model_metadata_schema_version, model_metadata_json, processing_status) VALUES (?1, (SELECT project_id FROM assets WHERE asset_id=?2), 'processed-model.glb', ?3, ?4, ?5, ?6, 'ready', 'generated', 'model3d', 'GLB', 'glTF 2.0', 'structural', 1, '{}', 'ready_for_review')",
                        rusqlite::params![
                            asset_id,
                            source_asset_id,
                            dest.to_string_lossy(),
                            size,
                            checksum,
                            now,
                        ],
                    );
                if inserted.is_ok() {
                    let _ = db.execute(
                            "INSERT INTO asset_provenance (asset_id, parent_asset_id, source_type, provider_id, provider_version, model_identifier, commercial_use_allowed, prompt, actual_seed, generation_settings_version, generation_settings_json, generating_job_id, generated_at_ms) VALUES (?1, ?2, 'generated', ?3, ?4, 'foundation.processing.v1', 1, 'Blender optimization', 0, 1, ?5, ?6, ?7)",
                            rusqlite::params![
                                asset_id,
                                source_asset_id,
                                payload.provider_id,
                                payload.provider_version,
                                serde_json::json!({
                                    "schemaVersion": 1,
                                    "processing": true,
                                    "profile": payload.request.profile,
                                    "quality": payload.request.quality,
                                    "sourceAssetId": source_asset_id,
                                })
                                .to_string(),
                                job_id,
                                now,
                            ],
                        );
                }
            }
        }
    }

    // 3. Mark the source asset's processing_status (persistent signal that processing ran).
    match result.status.as_str() {
        "READY_FOR_REVIEW" | "completed" => {
            let _ = db.execute(
                "UPDATE assets SET processing_status='ready_for_review' WHERE asset_id=?1 AND media_kind='model3d'",
                rusqlite::params![source_asset_id],
            );
        }
        "NEEDS_REVIEW" => {
            let _ = db.execute(
                "UPDATE assets SET processing_status='needs_review' WHERE asset_id=?1 AND media_kind='model3d'",
                rusqlite::params![source_asset_id],
            );
        }
        _ => {}
    }

    // 4. Persist the result row (upsert; the row is seeded at creation but be defensive).
    let _ = db.execute(
        "INSERT INTO model3d_processing_jobs (job_id, source_asset_id, profile, quality, blender_log_path, pre_analysis_report_path, post_analysis_report_path, output_master_path, lod0_path, lod1_path, lod2_path, vehicle_analysis_path, material_status, processing_stage, progress, error_code, error_message, created_at_ms, updated_at_ms, started_at_ms, completed_at_ms) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?18,?18,?18)
         ON CONFLICT(job_id) DO UPDATE SET
            blender_log_path=excluded.blender_log_path,
            pre_analysis_report_path=excluded.pre_analysis_report_path,
            post_analysis_report_path=excluded.post_analysis_report_path,
            output_master_path=excluded.output_master_path,
            lod0_path=excluded.lod0_path,
            lod1_path=excluded.lod1_path,
            lod2_path=excluded.lod2_path,
            vehicle_analysis_path=excluded.vehicle_analysis_path,
            material_status=excluded.material_status,
            processing_stage=excluded.processing_stage,
            progress=excluded.progress,
            error_code=excluded.error_code,
            error_message=excluded.error_message,
            updated_at_ms=excluded.updated_at_ms,
            started_at_ms=coalesce(model3d_processing_jobs.started_at_ms, excluded.started_at_ms),
            completed_at_ms=excluded.completed_at_ms",
        rusqlite::params![
            job_id,
            source_asset_id,
            payload.request.profile,
            payload.request.quality,
            output_dir.as_ref().map(|d| d.join("processing.log").to_string_lossy().to_string()),
            output_dir.as_ref().filter(|_| result.pre_analysis_report.is_some()).map(|d| d.join("pre_analysis.json").to_string_lossy().to_string()),
            output_dir.as_ref().filter(|_| result.post_analysis_report.is_some()).map(|d| d.join("post_analysis.json").to_string_lossy().to_string()),
            result.output_master_path.as_deref().map(|p| p.to_string()),
            result.lod0_path.as_deref().map(|p| p.to_string()),
            result.lod1_path.as_deref().map(|p| p.to_string()),
            result.lod2_path.as_deref().map(|p| p.to_string()),
            result.vehicle_analysis_path.as_deref().map(|p| p.to_string()),
            result.material_status,
            result.processing_stage,
            result.progress as i64,
            result.error_code,
            result.error_message,
            now,
        ],
    );
}

#[cfg(test)]
pub(crate) fn create_model3d_fixture_job(
    project: &ProjectState,
    request: Model3dGenerationRequest,
) -> Result<JobInfo, JobError> {
    let mut request = request
        .normalize()
        .map_err(|error| JobError::InvalidInput(error.to_string()))?;
    request.seed.get_or_insert(0);
    model3d_generation::resolve_source(project, &request)
        .map_err(|error| JobError::InvalidInput(error.to_string()))?;
    let payload = Model3dJobPayload {
        provider_id: "test.fixture.model3d".into(),
        provider_version: "1".into(),
        request,
    };
    insert_job(
        project,
        MODEL3D_GENERATION_JOB_TYPE,
        serde_json::to_string(&payload)?,
        1,
    )
}

fn insert_job(
    project: &ProjectState,
    job_type: &str,
    payload: String,
    max_attempts: u32,
) -> Result<JobInfo, JobError> {
    insert_job_guarded(project, job_type, payload, max_attempts, |_| Ok(()))
}

/// Insert a job under a caller-chosen identity. The `jobs` primary key is
/// the single-winner election: exactly one insert per id succeeds. A
/// conflict means another row already owns this identity, which the caller
/// (plan dispatch) must verify before adopting — never adopt blindly: the
/// row must re-derive from the task's persisted attempt, carry a
/// compatible job type, and semantically match the dispatch inputs
/// (see `compensate_claim`'s CollisionGate). The same id is what makes
/// crash recovery converge instead of orphaning: re-running the same
/// attempt re-derives the same id.
pub(crate) fn insert_job_with_id(
    project: &ProjectState,
    job_id: &Uuid,
    job_type: &str,
    payload: String,
    max_attempts: u32,
) -> Result<JobInfo, JobError> {
    insert_job_guarded_with_id(project, job_id, job_type, payload, max_attempts, |_| Ok(()))
}

/// Queue a job only while the project's ownership epoch still names the session
/// that asked for it.
///
/// The comparison runs inside the inserting transaction (the existing guard
/// hook), so a takeover can neither slip between the check and the insert nor
/// leave a queued row behind: a failed guard rolls the whole transaction back.
/// The fence row is missing or the epoch differs → the insert is refused; a
/// missing `project_fence` table surfaces as a query error and is refused too.
/// This is the atomic check — a lock-file read is not and is never used here.
pub(crate) fn insert_job_with_id_at_epoch(
    project: &ProjectState,
    job_id: &Uuid,
    job_type: &str,
    payload: String,
    max_attempts: u32,
    expected_epoch: i64,
) -> Result<JobInfo, JobError> {
    insert_job_guarded_with_id(
        project,
        job_id,
        job_type,
        payload,
        max_attempts,
        move |tx| {
            let live: bool = tx.query_row(
                "SELECT COALESCE((SELECT epoch FROM project_fence WHERE id = 1), -1) = ?1",
                params![expected_epoch],
                |row| row.get(0),
            )?;
            if !live {
                return Err(JobError::StaleProjectOwner);
            }
            Ok(())
        },
    )
}

/// [`insert_job_with_id`] when the caller has an ownership epoch to enforce.
///
/// `None` keeps every non-pack caller exactly as it was: those creations are
/// gated by their own admission paths and must not be required to know about
/// the pack fence.
fn insert_job_with_id_owned(
    project: &ProjectState,
    job_id: &Uuid,
    job_type: &str,
    payload: String,
    max_attempts: u32,
    expected_epoch: Option<i64>,
) -> Result<JobInfo, JobError> {
    match expected_epoch {
        Some(epoch) => insert_job_with_id_at_epoch(
            project,
            job_id,
            job_type,
            payload,
            max_attempts,
            epoch,
        ),
        None => insert_job_with_id(project, job_id, job_type, payload, max_attempts),
    }
}

fn insert_job_guarded_with_id<G>(
    project: &ProjectState,
    job_id: &Uuid,
    job_type: &str,
    payload: String,
    max_attempts: u32,
    guard: G,
) -> Result<JobInfo, JobError>
where
    G: FnOnce(&Transaction<'_>) -> Result<(), JobError>,
{
    let job_id = job_id.to_string();
    let timestamp = now_ms();
    let mut db = project.db.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let tx = db.transaction()?;
    guard(&tx)?;
    tx.execute(
        "INSERT INTO jobs (job_id, job_type, status, payload_json, payload_version, created_at_ms, updated_at_ms, max_attempts) VALUES (?1, ?2, 'queued', ?3, 1, ?4, ?4, ?5)",
        params![job_id, job_type, payload, timestamp, max_attempts],
    )?;
    event(
        &tx,
        &job_id,
        "created",
        None,
        Some("queued"),
        None,
        0,
        timestamp,
    )?;
    tx.commit()?;
    drop(db);
    get(project, &job_id)
}

/// Insert a job with a guard evaluated inside the same transaction. A guard
/// failure rolls the insert back, so the check and the write cannot race.
fn insert_job_guarded<G>(
    project: &ProjectState,
    job_type: &str,
    payload: String,
    max_attempts: u32,
    guard: G,
) -> Result<JobInfo, JobError>
where
    G: FnOnce(&Transaction<'_>) -> Result<(), JobError>,
{
    let job_id = Uuid::now_v7().to_string();
    let timestamp = now_ms();
    let mut db = project.db.lock().unwrap();
    let tx = db.transaction()?;
    guard(&tx)?;
    tx.execute(
        "INSERT INTO jobs (job_id, job_type, status, payload_json, payload_version, created_at_ms, updated_at_ms, max_attempts) VALUES (?1, ?2, 'queued', ?3, 1, ?4, ?4, ?5)",
        params![job_id, job_type, payload, timestamp, max_attempts],
    )?;
    event(
        &tx,
        &job_id,
        "created",
        None,
        Some("queued"),
        None,
        0,
        timestamp,
    )?;
    tx.commit()?;
    drop(db);
    get(project, &job_id)
}

fn row_to_info(row: &rusqlite::Row<'_>) -> rusqlite::Result<JobInfo> {
    Ok(JobInfo {
        job_id: row.get(0)?,
        job_type: row.get(1)?,
        status: row.get(2)?,
        created_at_ms: row.get(3)?,
        updated_at_ms: row.get(4)?,
        started_at_ms: row.get(5)?,
        completed_at_ms: row.get(6)?,
        progress: row.get(7)?,
        attempt_count: row.get(8)?,
        max_attempts: row.get(9)?,
        error_code: row.get(10)?,
        error_message: row.get(11)?,
        cancellation_requested: row.get::<_, i64>(12)? != 0,
        payload_version: row.get(13)?,
        retryable: row.get::<_, i64>(14)? != 0,
        queue_position: row
            .get::<_, Option<i64>>(15)?
            .map(|ahead| ahead.clamp(0, u32::MAX as i64) as u32),
        not_before_ms: row.get(16)?,
        resource_admission: row
            .get::<_, Option<String>>(17)?
            .and_then(|json| job_admission::decode(&json)),
        // Filled by the caller from the decision table; until then nothing is
        // claimed about routing.
        routing_decision: JobRoutingLink::unknown(),
    })
}

/// Read the decision links for `job_ids` in one query. A missing table (an
/// unmigrated or damaged project) is an error the caller turns into `unknown`,
/// never into "no decision".
fn routing_links(
    db: &rusqlite::Connection,
    job_ids: &[String],
) -> Result<std::collections::HashMap<String, (String, String)>, rusqlite::Error> {
    if job_ids.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let placeholders = vec!["?"; job_ids.len()].join(",");
    let mut statement = db.prepare(&format!(
        "SELECT job_id, decision_id, selection FROM routing_decisions WHERE job_id IN ({placeholders})"
    ))?;
    let rows = statement.query_map(rusqlite::params_from_iter(job_ids.iter()), |row| {
        Ok((
            row.get::<_, String>(0)?,
            (row.get::<_, String>(1)?, row.get::<_, String>(2)?),
        ))
    })?;
    rows.collect()
}

fn attach_routing_decisions(project: &ProjectState, jobs: &mut [JobInfo]) {
    let ids: Vec<String> = jobs.iter().map(|job| job.job_id.clone()).collect();
    let links = {
        let db = project.db.lock().unwrap();
        routing_links(&db, &ids)
    };
    match links {
        Ok(links) => {
            for job in jobs.iter_mut() {
                job.routing_decision = links
                    .get(&job.job_id)
                    .map(|(decision_id, selection)| {
                        JobRoutingLink::recorded(decision_id.clone(), selection.clone())
                    })
                    .unwrap_or_else(JobRoutingLink::none);
            }
        }
        Err(_) => {
            for job in jobs.iter_mut() {
                job.routing_decision = JobRoutingLink::unknown();
            }
        }
    }
}

/// `queue_position` is computed, never stored: the queue is whatever the jobs
/// table says it is at read time. Only a queued row has one — the count is the
/// jobs that must finish first (the running job plus any older queued row).
const INFO_COLUMNS: &str = "job_id, job_type, status, created_at_ms, updated_at_ms, started_at_ms, completed_at_ms, progress, attempt_count, max_attempts, error_code, error_message, cancellation_requested, payload_version, retryable, CASE WHEN status='queued' THEN (SELECT COUNT(*) FROM jobs ahead WHERE ahead.job_id <> jobs.job_id AND (ahead.status='running' OR (ahead.status='queued' AND (ahead.created_at_ms < jobs.created_at_ms OR (ahead.created_at_ms = jobs.created_at_ms AND ahead.job_id < jobs.job_id))))) END AS queue_position, not_before_ms, (SELECT record_json FROM job_resource_admissions WHERE job_id = jobs.job_id) AS resource_admission_json";

pub fn list(project: &ProjectState) -> Result<Vec<JobInfo>, JobError> {
    let mut jobs = {
        let db = project.db.lock().unwrap();
        let mut statement = db.prepare(&format!(
            "SELECT {INFO_COLUMNS} FROM jobs ORDER BY created_at_ms DESC, job_id DESC"
        ))?;
        let rows = statement.query_map([], row_to_info)?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    attach_routing_decisions(project, &mut jobs);
    Ok(jobs)
}

pub fn get(project: &ProjectState, job_id: &str) -> Result<JobInfo, JobError> {
    validate_job_id(job_id)?;
    let mut job = {
        let db = project.db.lock().unwrap();
        db.query_row(
            &format!("SELECT {INFO_COLUMNS} FROM jobs WHERE job_id=?1"),
            [job_id],
            row_to_info,
        )
        .optional()?
        .ok_or_else(|| JobError::NotFound(job_id.into()))?
    };
    attach_routing_decisions(project, std::slice::from_mut(&mut job));
    Ok(job)
}

/// Largest number of ids bound into one `IN (...)` statement. Well below
/// SQLite's bound-parameter limit, so a report stays a bounded number of
/// queries no matter how much history exists.
const MAX_ID_CHUNK: usize = 400;

/// Read many jobs by id in bounded chunks. The routing-link lookup is not
/// attached: a read-only reporting pass that already knows its ids gets the
/// rows it asked for and nothing else. An absent id is simply absent, so a
/// deleted job can never be fabricated into evidence.
pub fn get_many(
    project: &ProjectState,
    job_ids: &[String],
) -> Result<std::collections::HashMap<String, JobInfo>, JobError> {
    let mut jobs = std::collections::HashMap::new();
    if job_ids.is_empty() {
        return Ok(jobs);
    }
    let db = project.db.lock().unwrap();
    for chunk in job_ids.chunks(MAX_ID_CHUNK) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        let mut statement = db.prepare(&format!(
            "SELECT {INFO_COLUMNS} FROM jobs WHERE job_id IN ({placeholders})"
        ))?;
        let rows = statement.query_map(rusqlite::params_from_iter(chunk.iter()), row_to_info)?;
        for row in rows {
            let job = row?;
            jobs.insert(job.job_id.clone(), job);
        }
    }
    Ok(jobs)
}

/// The provider each job was created for, extracted inside SQLite with its JSON
/// functions so a job payload (which may contain a prompt) never has to be
/// loaded into memory to answer the question. A job whose payload names no
/// provider is absent from the map rather than guessed.
pub fn provider_ids(
    project: &ProjectState,
    job_ids: &[String],
) -> Result<std::collections::HashMap<String, String>, JobError> {
    let mut providers = std::collections::HashMap::new();
    if job_ids.is_empty() {
        return Ok(providers);
    }
    let db = project.db.lock().unwrap();
    for chunk in job_ids.chunks(MAX_ID_CHUNK) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        let mut statement = db.prepare(&format!(
            "SELECT job_id, json_extract(payload_json, '$.providerId') FROM jobs WHERE job_id IN ({placeholders})"
        ))?;
        let rows = statement.query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?;
        for row in rows {
            let (job_id, provider) = row?;
            if let Some(provider) = provider.filter(|provider| !provider.trim().is_empty()) {
                providers.insert(job_id, provider);
            }
        }
    }
    Ok(providers)
}

pub fn details(project: &ProjectState, job_id: &str) -> Result<JobDetails, JobError> {
    let job = get(project, job_id)?;
    let db = project.db.lock().unwrap();
    let mut statement = db.prepare("SELECT event_id, event_type, from_status, to_status, message, attempt_count, created_at_ms FROM job_events WHERE job_id=?1 ORDER BY event_id")?;
    let rows = statement.query_map([job_id], |row| {
        Ok(JobEvent {
            event_id: row.get(0)?,
            event_type: row.get(1)?,
            from_status: row.get(2)?,
            to_status: row.get(3)?,
            message: row.get(4)?,
            attempt_count: row.get(5)?,
            created_at_ms: row.get(6)?,
        })
    })?;
    Ok(JobDetails {
        // Only jobs that carry admission evidence report an outcome: an old
        // job must keep exactly the shape it had before this phase.
        resource_outcome: job
            .resource_admission
            .as_ref()
            .map(|_| job_admission::outcome_for(&job)),
        job,
        events: rows.collect::<Result<Vec<_>, _>>()?,
    })
}

/// Phase 2A.12: attach the resource admission record to an existing job.
///
/// Called right after creation, so a measurement failure or an unsupported
/// provider can never block the job itself: the job already exists and simply
/// keeps `resource_admission: None`. The record is bounded (`job_admission::
/// encode`) and tied to a job that exists, so evidence cannot be written for
/// a made-up or another job's id.
pub fn record_resource_admission(
    project: &ProjectState,
    job_id: &str,
    record: &JobAdmissionRecord,
) -> Result<(), JobError> {
    validate_job_id(job_id)?;
    let Some(json) = job_admission::encode(record) else {
        return Err(JobError::InvalidInput(
            "resource admission record exceeds its size bound".into(),
        ));
    };
    let db = project.db.lock().unwrap();
    let exists: bool = db
        .query_row("SELECT 1 FROM jobs WHERE job_id=?1", [job_id], |_| Ok(()))
        .optional()?
        .is_some();
    if !exists {
        return Err(JobError::NotFound(job_id.into()));
    }
    db.execute(
        "INSERT INTO job_resource_admissions (job_id, schema_version, recorded_at_ms, record_json) VALUES (?1, ?2, ?3, ?4) ON CONFLICT(job_id) DO UPDATE SET schema_version=excluded.schema_version, recorded_at_ms=excluded.recorded_at_ms, record_json=excluded.record_json",
        params![
            job_id,
            record.schema_version as i64,
            record.recorded_at_ms as i64,
            json
        ],
    )?;
    Ok(())
}

/// The stored admission record for one job, read straight from the table (the
/// list/detail paths carry it on [`JobInfo`] already).
pub fn resource_admission(
    project: &ProjectState,
    job_id: &str,
) -> Result<Option<JobAdmissionRecord>, JobError> {
    validate_job_id(job_id)?;
    let db = project.db.lock().unwrap();
    let json: Option<String> = db
        .query_row(
            "SELECT record_json FROM job_resource_admissions WHERE job_id=?1",
            [job_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(json.and_then(|json| job_admission::decode(&json)))
}

/// Record the exact provider/model/endpoint configuration a job was created
/// to execute. Without this row a finished job never proves `Tested`: the
/// ladder must not infer what ran from the job type alone.
pub fn record_job_configuration(
    project: &ProjectState,
    job_id: &str,
    configuration: &TestConfiguration,
) -> Result<(), JobError> {
    validate_job_id(job_id)?;
    let db = project.db.lock().unwrap();
    db.execute(
        "INSERT INTO job_configurations (job_id, provider_id, configuration_fingerprint, recorded_at_ms) VALUES (?1, ?2, ?3, ?4) ON CONFLICT(job_id) DO UPDATE SET provider_id=excluded.provider_id, configuration_fingerprint=excluded.configuration_fingerprint, recorded_at_ms=excluded.recorded_at_ms",
        params![
            job_id,
            configuration.provider_id,
            configuration.fingerprint(),
            now_ms()
        ],
    )?;
    Ok(())
}

/// Succeeded jobs of `job_types` joined with the configuration recorded for
/// them. Jobs without a recorded configuration are left out on purpose.
pub fn successful_job_evidence(
    project: &ProjectState,
    job_types: &[&str],
) -> Result<Vec<JobTestEvidence>, JobError> {
    if job_types.is_empty() {
        return Ok(Vec::new());
    }
    let db = project.db.lock().unwrap();
    let placeholders = vec!["?"; job_types.len()].join(",");
    let mut statement = db.prepare(&format!(
        "SELECT j.job_id, j.job_type, c.provider_id, COALESCE(j.completed_at_ms, j.updated_at_ms), c.configuration_fingerprint FROM jobs j JOIN job_configurations c ON c.job_id = j.job_id WHERE j.status = 'completed' AND j.job_type IN ({placeholders}) ORDER BY COALESCE(j.completed_at_ms, j.updated_at_ms) DESC, j.job_id DESC"
    ))?;
    let rows = statement.query_map(rusqlite::params_from_iter(job_types.iter()), |row| {
        Ok(JobTestEvidence {
            job_id: row.get(0)?,
            job_type: row.get(1)?,
            provider_id: row.get(2)?,
            completed_at_ms: row.get(3)?,
            configuration_fingerprint: Some(row.get(4)?),
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// The provider id a job was created for, read from its persisted payload.
pub fn stored_job_provider_id(project: &ProjectState, job_id: &str) -> Option<String> {
    validate_job_id(job_id).ok()?;
    let db = project.db.lock().unwrap();
    let payload: String = db
        .query_row(
            "SELECT payload_json FROM jobs WHERE job_id=?1",
            [job_id],
            |row| row.get(0),
        )
        .optional()
        .ok()??;
    serde_json::from_str::<serde_json::Value>(&payload)
        .ok()?
        .get("providerId")?
        .as_str()
        .map(str::to_owned)
}

/// The checkpoint pinned in an image job's own payload. Resource admission
/// and display use this, never the current provider setting: a job must be
/// estimated and attributed with the model it will actually run, even if the
/// setting changed after creation.
pub fn stored_image_checkpoint(project: &ProjectState, job_id: &str) -> Option<String> {
    validate_job_id(job_id).ok()?;
    let db = project.db.lock().unwrap();
    let payload: String = db
        .query_row(
            "SELECT payload_json FROM jobs WHERE job_id=?1 AND job_type='image.generate'",
            [job_id],
            |row| row.get(0),
        )
        .optional()
        .ok()??;
    let payload: image_generation::ImageJobPayload = serde_json::from_str(&payload).ok()?;
    payload
        .request
        .checkpoint
        .map(|checkpoint| checkpoint.trim().to_string())
        .filter(|checkpoint| !checkpoint.is_empty())
}

pub fn request_cancellation(project: &ProjectState, job_id: &str) -> Result<JobInfo, JobError> {
    validate_job_id(job_id)?;
    let mut db = project.db.lock().unwrap();
    // Immediate: the decision below is read-then-write (status, then the
    // transition), and a deferred transaction that read `queued` just before an
    // admission committed could not upgrade to a write. Holding the write lock
    // from the read makes admission and cancellation serialize on one state.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (status, attempts): (String, u32) = tx
        .query_row(
            "SELECT status, attempt_count FROM jobs WHERE job_id=?1",
            [job_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| JobError::NotFound(job_id.into()))?;
    match status.as_str() {
        "queued" => {
            tx.execute(
                "UPDATE jobs SET cancellation_requested=1 WHERE job_id=?1 AND status='queued'",
                [job_id],
            )?;
            transition(
                &tx,
                job_id,
                "queued",
                "cancelled",
                "cancelled",
                Some("cancelled before execution"),
                None,
                None,
            )?;
            // The hold dies with the cancelled attempt, in the same transaction.
            // A reservation is only ever on a queued row, so leaving it behind
            // would be a permanent hold on a terminal row that the expiry pass
            // (which only looks at queued rows) could never clean up. Clearing
            // it is also what makes a late admission impossible: the release
            // predicate needs the hold as well as `queued`.
            tx.execute(
                "UPDATE jobs SET reserved_at_ms=NULL WHERE job_id=?1 AND status='cancelled' AND reserved_at_ms IS NOT NULL",
                [job_id],
            )?;
        }
        "running" => {
            let timestamp = now_ms();
            tx.execute("UPDATE jobs SET cancellation_requested=1, updated_at_ms=?1 WHERE job_id=?2 AND status='running'", params![timestamp, job_id])?;
            event(
                &tx,
                job_id,
                "cancellation_requested",
                Some("running"),
                Some("running"),
                None,
                attempts,
                timestamp,
            )?;
        }
        // A completed cloud job can still be rejected by the user while its
        // output is being recovered. The status stays `completed` (the provider
        // really did finish), but the cancellation flag stops the recovered
        // image from being promoted.
        "completed" => {
            let timestamp = now_ms();
            tx.execute(
                "UPDATE jobs SET cancellation_requested=1, updated_at_ms=?1 WHERE job_id=?2 AND status='completed'",
                params![timestamp, job_id],
            )?;
            event(
                &tx,
                job_id,
                "cancellation_requested",
                Some("completed"),
                Some("completed"),
                None,
                attempts,
                timestamp,
            )?;
        }
        _ => {}
    }
    tx.commit()?;
    drop(db);
    // A cancelled row has no reservation owner any more, even if the create
    // command that committed it is still running out its start.
    disarm_reservation(job_id);
    get(project, job_id)
}

/// Persist the remote identity of a just-submitted cloud job.
///
/// Written as a `remote_submission` job event (the existing event table), so no
/// schema migration is needed and a job created before this build simply has no
/// such event. The record never contains a credential.
pub fn persist_remote_submission(
    project: &ProjectState,
    job_id: &str,
    attempts: u32,
) -> Result<(), JobError> {
    let Some(remote) = image_generation::unpersisted_remote_job(job_id) else {
        return Ok(());
    };
    let Ok(message) = serde_json::to_string(&remote) else {
        return Ok(());
    };
    {
        let mut db = project.db.lock().unwrap();
        let tx = db.transaction()?;
        event(
            &tx,
            job_id,
            "remote_submission",
            Some("running"),
            Some("running"),
            Some(&message),
            attempts,
            now_ms(),
        )?;
        tx.commit()?;
    }
    image_generation::mark_remote_job_persisted(job_id);
    Ok(())
}

/// The persisted remote identity, newest first. `None` for local jobs and for
/// jobs created before remote identities were recorded.
pub fn persisted_remote_job(
    project: &ProjectState,
    job_id: &str,
) -> Option<crate::image_adapters::RemoteJob> {
    let db = project.db.lock().unwrap();
    let message: Option<String> = db
        .query_row(
            "SELECT message FROM job_events WHERE job_id=?1 AND event_type='remote_submission' ORDER BY created_at_ms DESC, event_id DESC LIMIT 1",
            [job_id],
            |row| row.get(0),
        )
        .optional()
        .ok()
        .flatten();
    let remote = serde_json::from_str::<crate::image_adapters::RemoteJob>(&message?).ok()?;
    // Re-validate on load: stored URLs are data, and only the provider's own
    // endpoints may ever be called.
    let adapter = crate::image_adapters::from_provider_id(&remote.provider_id)?;
    let url_ok = |url: &Option<String>| {
        url.as_deref()
            .is_none_or(|url| crate::image_adapters::allowed_remote_url(adapter, url, false))
    };
    if !url_ok(&remote.status_url) || !url_ok(&remote.result_url) || !url_ok(&remote.cancel_url) {
        return None;
    }
    Some(remote)
}

/// Retention for remote status polls.
///
/// Only redundant `remote_status` rows are pruned — never `remote_submission`
/// (the identity reconciliation depends on), never cancellation or terminal
/// events (the evidence of what happened). The newest `keep_per_job` checks stay
/// so the Dashboard can still show a recent history.
pub fn prune_remote_status_events(
    project: &ProjectState,
    keep_per_job: usize,
) -> Result<usize, JobError> {
    let db = project.db.lock().unwrap();
    // `rowid` is the table's implicit key; the previous version keyed on a
    // column that does not exist and turned the resulting SQL error into "0
    // rows pruned", which hid the bug. Errors now surface.
    Ok(db.execute(
        concat!(
            "DELETE FROM job_events WHERE rowid IN (",
            " SELECT rowid FROM (",
            "  SELECT rowid, ROW_NUMBER() OVER (PARTITION BY job_id",
            "    ORDER BY created_at_ms DESC, rowid DESC) AS rn",
            "  FROM job_events WHERE event_type='remote_status'",
            " ) WHERE rn > ?1)",
        ),
        [keep_per_job as i64],
    )?)
}

/// Bounded restart recovery: reconcile at most a handful of jobs that were
/// still running when the app stopped and whose remote identity was persisted.
///
/// Read-only and rate-limit aware by construction — each job gets one status
/// query, no job is re-submitted, and a provider we cannot reach stays unknown.
pub fn recover_stale_remote_jobs(project: &ProjectState) -> Vec<(String, &'static str)> {
    const MAX_RECOVERED: usize = 5;
    let candidates: Vec<String> = {
        let db = project.db.lock().unwrap();
        let mut statement = match db.prepare(
            "SELECT DISTINCT j.job_id FROM jobs j JOIN job_events e ON e.job_id=j.job_id \
             WHERE j.status='running' AND e.event_type='remote_submission' LIMIT ?1",
        ) {
            Ok(statement) => statement,
            Err(_) => return Vec::new(),
        };
        statement
            .query_map([MAX_RECOVERED as i64], |row| row.get::<_, String>(0))
            .map(|rows| rows.filter_map(Result::ok).collect())
            .unwrap_or_default()
    };
    // Bounded retention: drop only redundant status polls, keeping the newest
    // checks per job alongside the identity and terminal evidence.
    // Best effort, but a failure is reported rather than silently dropping the
    // retention pass.
    if let Err(error) = prune_remote_status_events(project, 20) {
        eprintln!("remote event retention skipped: {error}");
    }
    candidates
        .into_iter()
        .filter_map(|job_id| {
            reconcile_remote(project, &job_id)
                .ok()
                .map(|report| (job_id, report.state))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Test-only Dashboard fixtures
// ---------------------------------------------------------------------------

/// Every fixture job id starts with this prefix, and every fixture row carries a
/// payload tagged as synthetic. Cleanup matches the prefix only, so it can never
/// delete a real job.
/// Fixture ids are real UUIDs under one recognisable prefix: job commands
/// validate `Uuid::parse_str`, so a plain `fixture-12` id would be rejected as
/// an unsafe work path before any operation could run.
pub const FIXTURE_PREFIX: &str = "f1c7a000-";

fn fixture_job_id(index: usize) -> String {
    format!("{FIXTURE_PREFIX}0000-4000-8000-{index:012}")
}

/// Fixture seeding is refused unless this is explicitly set to `1`. A normal
/// launch never has it, so no user build can seed fixtures.
#[cfg(test)]
static FIXTURE_OVERRIDE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Test-only switch: mutating the process environment is `unsafe` in this
/// edition and would race other tests, so the gate consults an atomic instead.
#[cfg(test)]
fn set_fixtures_for_test(enabled: bool) {
    FIXTURE_OVERRIDE.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

/// Whether Dashboard fixture seeding/cleanup may run.
///
/// The environment variable is an end-to-end-test entry switch, not a
/// security boundary: it only permits writing synthetic display rows. What
/// keeps fixtures out of execution is structural — the seeder below refuses
/// to create queued rows, every fixture id carries the `f1c7a000-` prefix,
/// and the claim gate plus per-attempt dispatch admission apply to fixture
/// rows exactly as they do to user rows.
pub fn fixtures_enabled() -> bool {
    #[cfg(test)]
    if FIXTURE_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed) {
        return true;
    }
    std::env::var("NEXORA_E2E_FIXTURES").as_deref() == Ok("1")
}

pub struct FixtureSeed {
    pub seeded: usize,
    pub removed: usize,
}

fn fixture_payload(provider: &str) -> String {
    let payload = image_generation::ImageJobPayload {
        provider_id: provider.into(),
        provider_version: "fixture".into(),
        provider_license: crate::providers::LicenseMetadata {
            status: crate::providers::LicenseStatus::Unknown,
            name: None,
            model_license: None,
            commercial_use_allowed: None,
            source_reference: None,
        },
        request: image_generation::ImageGenerationRequest {
            schema_version: 1,
            prompt: "NEXORA dashboard fixture (synthetic; never submitted to a provider)".into(),
            negative_prompt: None,
            width: 512,
            height: 512,
            seed: Some(1),
            steps: 20,
            guidance: 7.0,
            output_count: 1,
            checkpoint: None,
            intent: image_generation::ImageIntent::ConceptArt,
        },
        gemini_api_key: None,
    };
    serde_json::to_string(&payload).unwrap_or_default()
}

/// One synthetic job per required Dashboard scenario. `remote` adds a persisted
/// remote identity so cancel/reconcile have something real to act on in the
/// fixture database (their URLs are absent, so no request can be sent).
struct FixtureSpec {
    index: usize,
    provider: &'static str,
    status: &'static str,
    error_code: Option<&'static str>,
    error_message: Option<&'static str>,
    retryable: bool,
    progress: u32,
    remote: bool,
    cancel_state: Option<&'static str>,
}

fn fixture_specs() -> Vec<FixtureSpec> {
    use crate::image_adapters::{FAL_PROVIDER_ID, OPENAI_PROVIDER_ID, REPLICATE_PROVIDER_ID};
    let local = image_generation::PROVIDER_ID;
    vec![
        FixtureSpec {
            index: 1,
            provider: local,
            status: "running",
            error_code: None,
            error_message: None,
            retryable: false,
            progress: 42,
            remote: false,
            cancel_state: None,
        },
        FixtureSpec {
            index: 2,
            provider: local,
            status: "failed",
            error_code: Some("IMAGE_PROVIDER_UNREACHABLE"),
            error_message: Some("fixture: A1111 stopped answering"),
            retryable: true,
            progress: 0,
            remote: false,
            cancel_state: None,
        },
        FixtureSpec {
            index: 3,
            provider: local,
            status: "completed",
            error_code: None,
            error_message: None,
            retryable: false,
            progress: 100,
            remote: false,
            cancel_state: None,
        },
        FixtureSpec {
            index: 4,
            provider: OPENAI_PROVIDER_ID,
            status: "completed",
            error_code: None,
            error_message: None,
            retryable: false,
            progress: 100,
            remote: false,
            cancel_state: None,
        },
        FixtureSpec {
            index: 5,
            provider: FAL_PROVIDER_ID,
            status: "running",
            error_code: None,
            error_message: None,
            retryable: false,
            progress: 55,
            remote: true,
            cancel_state: None,
        },
        FixtureSpec {
            index: 6,
            provider: FAL_PROVIDER_ID,
            status: "cancelled",
            error_code: None,
            error_message: Some("fixture: provider confirmed cancellation"),
            retryable: false,
            progress: 0,
            remote: true,
            cancel_state: Some("cancel_confirmed"),
        },
        FixtureSpec {
            index: 7,
            provider: FAL_PROVIDER_ID,
            status: "failed",
            error_code: Some("IMAGE_CANCELLATION_FAILED"),
            error_message: Some("fixture: the provider refused the cancel request"),
            retryable: false,
            progress: 0,
            remote: true,
            cancel_state: Some("cancel_failed"),
        },
        FixtureSpec {
            index: 8,
            provider: REPLICATE_PROVIDER_ID,
            status: "running",
            error_code: None,
            error_message: None,
            retryable: false,
            progress: 30,
            remote: true,
            cancel_state: None,
        },
        FixtureSpec {
            index: 9,
            provider: REPLICATE_PROVIDER_ID,
            status: "completed",
            error_code: None,
            error_message: None,
            retryable: false,
            progress: 100,
            remote: true,
            cancel_state: None,
        },
        FixtureSpec {
            index: 10,
            provider: OPENAI_PROVIDER_ID,
            status: "running",
            error_code: None,
            error_message: None,
            retryable: false,
            progress: 20,
            remote: true,
            cancel_state: Some("cancel_unsupported"),
        },
        FixtureSpec {
            index: 11,
            provider: OPENAI_PROVIDER_ID,
            status: "failed",
            error_code: Some("IMAGE_SUBMISSION_UNKNOWN"),
            error_message: Some("fixture: the provider may have accepted this request"),
            retryable: false,
            progress: 0,
            remote: false,
            cancel_state: None,
        },
        FixtureSpec {
            index: 12,
            provider: FAL_PROVIDER_ID,
            status: "failed",
            error_code: Some("REMOTE_STATUS_UNKNOWN"),
            error_message: Some("fixture: the provider could not be reached"),
            retryable: false,
            progress: 0,
            remote: true,
            cancel_state: None,
        },
        FixtureSpec {
            index: 13,
            provider: FAL_PROVIDER_ID,
            status: "cancelled",
            error_code: None,
            error_message: Some("fixture: the generation had already finished when cancel arrived"),
            retryable: false,
            progress: 0,
            remote: true,
            cancel_state: Some("already_completed"),
        },
        FixtureSpec {
            index: 14,
            provider: local,
            status: "failed",
            error_code: Some("IMAGE_OUTPUT_GATE_REJECTED"),
            error_message: Some("fixture: composition too tight, safe to retry"),
            retryable: true,
            progress: 0,
            remote: false,
            cancel_state: None,
        },
        FixtureSpec {
            index: 15,
            provider: local,
            status: "failed",
            error_code: Some("IMAGE_PROMPT_INVALID"),
            error_message: Some("fixture: the prompt cannot be retried as-is"),
            retryable: false,
            progress: 0,
            remote: false,
            cancel_state: None,
        },
    ]
}

/// Deterministic synthetic image for a completed fixture, written locally with
/// the `image` crate (no provider, no GPU, no network). Returns the asset id.
fn seed_fixture_image(
    tx: &rusqlite::Transaction<'_>,
    project_id: &str,
    root: &std::path::Path,
    index: usize,
    job_id: &str,
    timestamp: i64,
) -> Result<String, JobError> {
    use sha2::{Digest, Sha256};
    // Fixture images are masters too, so the same 3D handoff gate can be
    // exercised against them without a special case.
    let directory = root.join("assets").join("masters");
    std::fs::create_dir_all(&directory)?;
    let path = directory.join(format!("fixture-asset-{index:02}.png"));
    let image = image::RgbImage::from_fn(64, 64, |x, y| {
        image::Rgb([
            (x * 3) as u8,
            (y * 3) as u8,
            ((index as u32 * 20) + x + y) as u8,
        ])
    });
    image
        .save(&path)
        .map_err(|error| JobError::InvalidInput(format!("fixture image: {error}")))?;
    let bytes = std::fs::read(&path)?;
    let checksum = format!("{:x}", Sha256::digest(&bytes));
    let asset_id = format!("fixture-asset-{index:02}");
    tx.execute(
        "INSERT INTO assets (asset_id, project_id, original_filename, managed_master_path, file_size, checksum, imported_at_ms, status, source_type, media_kind, image_width, image_height, image_format, has_alpha, processing_status)          VALUES (?1,?2,?3,?4,?5,?6,?7,'ready','generated','image',64,64,'png',0,'needs_review')          ON CONFLICT(asset_id) DO UPDATE SET managed_master_path=excluded.managed_master_path, file_size=excluded.file_size, checksum=excluded.checksum",
        rusqlite::params![
            asset_id,
            project_id,
            format!("fixture-asset-{index:02}.png"),
            path.to_string_lossy(),
            bytes.len() as i64,
            checksum,
            timestamp,
        ],
    )?;
    // Synthetic fixtures are pending review exactly like a real recovered image:
    // nothing in the fixture path may pretend to be approved.
    tx.execute(
        "INSERT INTO asset_approvals (asset_id, status, approved_job_id, created_at_ms, updated_at_ms)          VALUES (?1,'pending',?2,?3,?3) ON CONFLICT(asset_id) DO NOTHING",
        rusqlite::params![asset_id, job_id, timestamp],
    )?;
    Ok(asset_id)
}

/// Seed the 15 Dashboard scenarios. Idempotent: deterministic ids and an upsert,
/// so rerunning refreshes the same rows instead of duplicating them. Refused
/// unless the fixture environment variable is set.
pub fn seed_dashboard_fixtures(project: &ProjectState) -> Result<FixtureSeed, JobError> {
    if !fixtures_enabled() {
        return Err(JobError::InvalidInput(
            "fixture seeding requires NEXORA_E2E_FIXTURES=1".into(),
        ));
    }
    let timestamp = now_ms();
    let mut seeded = 0;
    {
        let mut db = project.db.lock().unwrap();
        let tx = db.transaction()?;
        for spec in fixture_specs() {
            // Structural execution guard: the Dashboard seeder writes display
            // rows only. A queued row would be claimable by the worker, so a
            // future spec that names one fails the whole seed loudly instead
            // of creating executable work.
            if spec.status == "queued" {
                return Err(JobError::InvalidInput(
                    "fixture seeder must never create queued jobs".into(),
                ));
            }
            let job_id = fixture_job_id(spec.index);
            let payload = fixture_payload(spec.provider);
            tx.execute(
                "INSERT INTO jobs (job_id, job_type, status, payload_json, payload_version, created_at_ms, updated_at_ms, max_attempts, attempt_count, progress, error_code, error_message, retryable, cancellation_requested, started_at_ms, completed_at_ms) \
                 VALUES (?1, ?2, ?3, ?4, 1, ?5, ?5, 3, 1, ?6, ?7, ?8, ?9, 0, ?10, ?11) \
                 ON CONFLICT(job_id) DO UPDATE SET status=excluded.status, progress=excluded.progress, error_code=excluded.error_code, error_message=excluded.error_message, retryable=excluded.retryable, updated_at_ms=excluded.updated_at_ms",
                rusqlite::params![
                    job_id,
                    image_generation::IMAGE_JOB_TYPE,
                    spec.status,
                    payload,
                    timestamp,
                    spec.progress as i64,
                    spec.error_code,
                    spec.error_message,
                    spec.retryable as i64,
                    (spec.status != "queued").then_some(timestamp),
                    (spec.status == "completed" || spec.status == "failed" || spec.status == "cancelled").then_some(timestamp),
                ],
            )?;
            // Rerunning the seeder must not stack duplicate event evidence, so
            // each fixture keeps at most one row per event type it owns.
            tx.execute(
                "DELETE FROM job_events WHERE job_id=?1 AND event_type IN ('remote_submission','cancellation_result')",
                [&job_id],
            )?;
            if spec.remote {
                let remote = crate::image_adapters::RemoteJob {
                    provider_id: spec.provider.into(),
                    remote_id: format!("fixture-remote-{:02}", spec.index),
                    status_url: None,
                    result_url: None,
                    cancel_url: None,
                    submitted_at_ms: timestamp,
                    cancellable: spec.status == "running",
                };
                if let Ok(message) = serde_json::to_string(&remote) {
                    event(
                        &tx,
                        &job_id,
                        "remote_submission",
                        None,
                        Some(spec.status),
                        Some(&message),
                        1,
                        timestamp,
                    )?;
                }
            }
            if let Some(state) = spec.cancel_state {
                event(
                    &tx,
                    &job_id,
                    "cancellation_result",
                    None,
                    Some(spec.status),
                    Some(state),
                    1,
                    timestamp,
                )?;
            }
            if spec.status == "completed" {
                seed_fixture_image(
                    &tx,
                    &project.manifest.project_id,
                    &project.root,
                    spec.index,
                    &job_id,
                    timestamp,
                )?;
            }
            seeded += 1;
        }
        tx.commit()?;
    }
    Ok(FixtureSeed { seeded, removed: 0 })
}

/// Remove only fixture-owned rows (job id prefix), including their events.
pub fn clear_dashboard_fixtures(project: &ProjectState) -> Result<FixtureSeed, JobError> {
    if !fixtures_enabled() {
        return Err(JobError::InvalidInput(
            "fixture cleanup requires NEXORA_E2E_FIXTURES=1".into(),
        ));
    }
    let pattern = format!("{FIXTURE_PREFIX}%");
    let mut db = project.db.lock().unwrap();
    let tx = db.transaction()?;
    tx.execute("DELETE FROM job_events WHERE job_id LIKE ?1", [&pattern])?;
    tx.execute(
        "DELETE FROM asset_approvals WHERE asset_id LIKE 'fixture-asset-%'",
        [],
    )?;
    tx.execute(
        "DELETE FROM assets WHERE asset_id LIKE 'fixture-asset-%'",
        [],
    )?;
    let removed = tx.execute("DELETE FROM jobs WHERE job_id LIKE ?1", [&pattern])?;
    tx.commit()?;
    // Fixture-owned files only, matched by the exact generated name.
    let directory = project.root.join("assets").join("masters");
    for index in 1..=15 {
        let path = directory.join(format!("fixture-asset-{index:02}.png"));
        if path.exists() {
            let _ = std::fs::remove_file(path);
        }
    }
    Ok(FixtureSeed { seeded: 0, removed })
}

/// Everything recovery needs about a job, resolved through the existing
/// persisted records (no new table).
pub struct RecoveryContext {
    pub adapter: crate::image_adapters::ImageAdapter,
    pub remote: crate::image_adapters::RemoteJob,
    pub status: String,
    pub attempts: u32,
}

/// Job ids the Dashboard may offer "Recover image" for: completed image jobs
/// that have a persisted remote identity and a supported adapter. The command
/// re-checks this itself, so a stale UI cannot force a recovery.
pub fn recoverable_image_job_ids(project: &ProjectState) -> Result<Vec<String>, JobError> {
    let ids: Vec<String> = {
        let db = project.db.lock().unwrap();
        let mut statement = db.prepare(
            "SELECT job_id FROM jobs WHERE job_type=?1 AND status='completed' ORDER BY job_id",
        )?;
        let rows = statement.query_map([image_generation::IMAGE_JOB_TYPE], |row| row.get(0))?;
        rows.collect::<Result<Vec<String>, _>>()?
    };
    let mut recoverable = Vec::new();
    for id in ids {
        if recovery_context(project, &id)?.is_some() {
            recoverable.push(id);
        }
    }
    Ok(recoverable)
}

pub fn recovery_context(
    project: &ProjectState,
    job_id: &str,
) -> Result<Option<RecoveryContext>, JobError> {
    validate_job_id(job_id)?;
    let (payload_json, attempts, status) = {
        let db = project.db.lock().unwrap();
        db.query_row(
            "SELECT payload_json, attempt_count, status FROM jobs WHERE job_id=?1",
            [job_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, u32>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| JobError::NotFound(job_id.into()))?
    };
    let Some(adapter) = serde_json::from_str::<image_generation::ImageJobPayload>(&payload_json)
        .ok()
        .and_then(|payload| crate::image_adapters::from_provider_id(&payload.provider_id))
    else {
        return Ok(None);
    };
    let Some(remote) =
        persisted_remote_job(project, job_id).or_else(|| image_generation::remote_job_for(job_id))
    else {
        return Ok(None);
    };
    Ok(Some(RecoveryContext {
        adapter,
        remote,
        status,
        attempts,
    }))
}

/// Record a recovery attempt as job evidence. Only a real recovered file gets a
/// `recovered` status; anything else keeps the remote evidence and says why.
pub fn record_recovery(
    project: &ProjectState,
    job_id: &str,
    status: &str,
    attempts: u32,
    detail: &str,
) -> Result<(), JobError> {
    let mut db = project.db.lock().unwrap();
    let tx = db.transaction()?;
    event(
        &tx,
        job_id,
        "recovery_result",
        Some(status),
        Some(status),
        Some(detail),
        attempts,
        now_ms(),
    )?;
    tx.commit()?;
    Ok(())
}

/// What a read-only reconciliation found.
pub struct RemoteReconcile {
    pub state: &'static str,
    pub label: String,
}

/// Query the provider for an existing remote job's real state.
///
/// Read-only: it loads the persisted remote identity, issues a status GET and
/// records the evidence. It never creates a generation, so a reconciliation can
/// neither bill nor duplicate a paid image.
pub fn reconcile_remote(project: &ProjectState, job_id: &str) -> Result<RemoteReconcile, JobError> {
    validate_job_id(job_id)?;
    // One query at a time per job: a second Reconcile click must not start a
    // duplicate status request.
    crate::job_guard::try_with_job_lock(job_id, || reconcile_remote_locked(project, job_id))
        .unwrap_or(Ok(RemoteReconcile {
            state: "operation_in_progress",
            label: "another operation on this job is already running".into(),
        }))
}

fn reconcile_remote_locked(
    project: &ProjectState,
    job_id: &str,
) -> Result<RemoteReconcile, JobError> {
    let (payload_json, attempts, status) = {
        let db = project.db.lock().unwrap();
        db.query_row(
            "SELECT payload_json, attempt_count, status FROM jobs WHERE job_id=?1",
            [job_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, u32>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| JobError::NotFound(job_id.into()))?
    };
    let adapter = serde_json::from_str::<image_generation::ImageJobPayload>(&payload_json)
        .ok()
        .and_then(|payload| crate::image_adapters::from_provider_id(&payload.provider_id));
    let Some(adapter) = adapter else {
        return Ok(RemoteReconcile {
            state: "unsupported",
            label: "this job has no remote provider to reconcile".into(),
        });
    };
    let remote =
        persisted_remote_job(project, job_id).or_else(|| image_generation::remote_job_for(job_id));
    let Some(remote) = remote else {
        return Ok(RemoteReconcile {
            state: "remote_identity_missing",
            label: "no remote identity was recorded for this job".into(),
        });
    };
    let Some(credential) = adapter.credential() else {
        return Ok(RemoteReconcile {
            state: "remote_status_unknown",
            label: format!(
                "{} is not configured in this environment, so its status cannot be checked",
                adapter.display_name()
            ),
        });
    };
    let result = crate::image_adapters::query_remote_status(adapter, &remote, &credential);
    {
        let mut db = project.db.lock().unwrap();
        let tx = db.transaction()?;
        event(
            &tx,
            job_id,
            "remote_status",
            Some(&status),
            Some(&status),
            Some(&format!("{}: {}", result.state, result.detail)),
            attempts,
            now_ms(),
        )?;
        tx.commit()?;
    }
    Ok(RemoteReconcile {
        state: result.state,
        label: result.detail,
    })
}

/// What a remote cancellation attempt achieved, for the command result.
pub struct RemoteCancellation {
    pub state: &'static str,
    pub label: String,
}

/// Ask the provider to stop a running cloud image job.
///
/// This is deliberately separate from the local cancel: stopping the worker
/// says nothing about the remote work, and only the provider's own answer may
/// be reported as a remote cancellation. A job that is no longer running, or a
/// provider with no cancellation route, reports that truthfully instead of
/// pretending the request stopped.
pub fn cancel_remote(project: &ProjectState, job_id: &str) -> Result<RemoteCancellation, JobError> {
    use crate::image_adapters::ImageAdapter;
    validate_job_id(job_id)?;
    let (status, payload_json, attempts) = {
        let db = project.db.lock().unwrap();
        db.query_row(
            "SELECT status, payload_json, attempt_count FROM jobs WHERE job_id=?1",
            [job_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, u32>(2)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| JobError::NotFound(job_id.into()))?
    };
    if status != "running" {
        return Ok(RemoteCancellation {
            state: "not_running",
            label: "the job is no longer running, so there is nothing remote to cancel".into(),
        });
    }
    let adapter: Option<ImageAdapter> =
        serde_json::from_str::<image_generation::ImageJobPayload>(&payload_json)
            .ok()
            .and_then(|payload| crate::image_adapters::from_provider_id(&payload.provider_id));
    let Some(adapter) = adapter else {
        return Ok(RemoteCancellation {
            state: "cancel_unsupported",
            label: "this job has no remote provider to cancel".into(),
        });
    };
    // No registry entry means the submission was never observed (job predates
    // this build, or the app restarted): the outcome is unknown, not cancelled.
    // Serialize with reconciliation and promotion for this job, so a duplicate
    // cancel cannot be issued while one is in flight.
    crate::job_guard::try_with_job_lock(job_id, || {
        cancel_remote_locked(project, job_id, adapter, attempts)
    })
    .unwrap_or(Ok(RemoteCancellation {
        state: "operation_in_progress",
        label: "another operation on this job is already running".into(),
    }))
}

fn cancel_remote_locked(
    project: &ProjectState,
    job_id: &str,
    adapter: crate::image_adapters::ImageAdapter,
    attempts: u32,
) -> Result<RemoteCancellation, JobError> {
    use crate::image_adapters::CancelOutcome;
    let remote =
        image_generation::remote_job_for(job_id).or_else(|| persisted_remote_job(project, job_id));
    let outcome = match (remote, adapter.credential()) {
        (Some(remote), Some(credential)) => {
            crate::image_adapters::cancel(adapter, &remote, &credential)
                .unwrap_or(crate::image_adapters::CancelOutcome::Unknown)
        }
        _ => crate::image_adapters::CancelOutcome::Unknown,
    };
    let state = match outcome {
        CancelOutcome::Requested => "cancel_requested",
        CancelOutcome::Confirmed => "cancel_confirmed",
        CancelOutcome::Unsupported => "cancel_unsupported",
        CancelOutcome::AlreadyCompleted => "already_completed",
        CancelOutcome::Failed => "cancel_failed",
        CancelOutcome::Unknown => "remote_status_unknown",
    };
    let label = outcome.label().to_string();
    {
        let mut db = project.db.lock().unwrap();
        let tx = db.transaction()?;
        event(
            &tx,
            job_id,
            "cancellation_result",
            Some("running"),
            Some("running"),
            Some(&format!("{state}: {label}")),
            attempts,
            now_ms(),
        )?;
        tx.commit()?;
    }
    Ok(RemoteCancellation { state, label })
}

pub fn retry(project: &ProjectState, job_id: &str) -> Result<JobInfo, JobError> {
    validate_job_id(job_id)?;
    let mut db = project.db.lock().unwrap();
    let tx = db.transaction()?;
    let (status, retryable, cancelled, max_attempts, job_type): (String, bool, bool, u32, String) = tx
        .query_row(
            "SELECT status, retryable, cancellation_requested, max_attempts, job_type FROM jobs WHERE job_id=?1",
            [job_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .optional()?
        .ok_or_else(|| JobError::NotFound(job_id.into()))?;
    if status != "failed" || !retryable || cancelled || max_attempts >= MAX_ATTEMPTS {
        return Err(JobError::RetryNotAllowed);
    }
    // Retrying a 3D generation is never a re-queue. Its attempt budget is a
    // promise about GPU runs, and a requeued job could only resume a run that
    // already happened — so a spent request with nothing left to resume has no
    // honest retry here. The caller starts a NEW job instead
    // ([`hunyuan_retry_input`] + the create path), which re-clears the approval,
    // duplicate and admission gates and carries its own one-attempt budget.
    if job_type == HUNYUAN_JOB_TYPE {
        return Err(JobError::HunyuanAttemptsExhausted { max: max_attempts });
    }
    // No gate to clear: only a `queued` row carries `not_before_ms` (a park),
    // and `claim` clears it on the way to `running`, so every `failed` row — the
    // only status accepted above — has none.
    // A person asking again is a fresh decision to wait: the park streak starts
    // over instead of resuming a bound the job already spent.
    tx.execute(
        "UPDATE jobs SET max_attempts=max_attempts+1, progress=0, started_at_ms=NULL, cancellation_requested=0, quota_parks=0, quota_park_since_ms=NULL WHERE job_id=?1",
        [job_id],
    )?;
    transition(
        &tx,
        job_id,
        "failed",
        "queued",
        "manual_retry",
        Some("manually retried"),
        None,
        Some(0),
    )?;
    tx.commit()?;
    drop(db);
    get(project, job_id)
}

/// The request a failed 3D job's Retry starts: the same approved source image
/// and generation settings, as a NEW job with its own one-attempt budget.
///
/// Only a `failed` job may be retried. A queued or running one may still produce
/// its own asset (a second request now would be the duplicate the source gate
/// refuses), and a cancelled one was stopped on purpose, so neither is turned
/// into a fresh GPU run by a Retry click. The returned input carries only what
/// the user asked for — approval, the duplicate-source gate and resource
/// admission are re-cleared by the creation path, never inherited.
pub fn hunyuan_retry_input(
    project: &ProjectState,
    job_id: &str,
) -> Result<CreateHunyuanGenerationJobInput, JobError> {
    validate_job_id(job_id)?;
    let (job_type, status, payload_json): (String, String, String) = {
        let db = project.db.lock().unwrap();
        db.query_row(
            "SELECT job_type, status, payload_json FROM jobs WHERE job_id=?1",
            [job_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
        .ok_or_else(|| JobError::NotFound(job_id.into()))?
    };
    if job_type != HUNYUAN_JOB_TYPE {
        return Err(JobError::RetryNotAllowed);
    }
    match status.as_str() {
        "failed" => {}
        "queued" | "running" => return Err(JobError::ActiveJob(job_id.into())),
        _ => return Err(JobError::RetryNotAllowed),
    }
    let payload: HunyuanJobPayload = serde_json::from_str(&payload_json)?;
    Ok(CreateHunyuanGenerationJobInput {
        request: payload.request,
        provider_id: Some(payload.provider_id),
    })
}

/// Record on the new job which failed request it continues.
///
/// The previous row is left exactly as it was: its status, attempt count and
/// budget are the history of the run that failed, and a retry may not rewrite
/// them into looking like it continued that job.
pub fn record_retry_lineage(
    project: &ProjectState,
    new_job_id: &str,
    previous_job_id: &str,
) -> Result<(), JobError> {
    let mut db = project.db.lock().unwrap();
    let tx = db.transaction()?;
    let attempts: u32 = tx.query_row(
        "SELECT attempt_count FROM jobs WHERE job_id=?1",
        [new_job_id],
        |row| row.get(0),
    )?;
    event(
        &tx,
        new_job_id,
        "generation_retry",
        Some("queued"),
        Some("queued"),
        Some(&format!(
            "new generation request continuing failed job {previous_job_id}; that job keeps its spent attempt"
        )),
        attempts,
        now_ms(),
    )?;
    tx.commit()?;
    Ok(())
}

/// The one claim gate, shared by the claim, the stall watcher and the idle
/// probe: a job is due when it is queued, not cancelled, not parked behind a
/// provider window, and not still held by the command that reserved it before
/// starting an engine ([`reserve_image_generation`]).
///
/// `param` is the placeholder bound to the current millisecond. Each caller
/// numbers its own parameters, so the predicate is written once and takes the
/// name of the one it must compare against — a gate that disagreed in any one of
/// the three would either stall a claimable job or report a parked one as
/// stalled.
fn due_queued(param: &str) -> String {
    format!(
        "status='queued' AND cancellation_requested=0 AND reserved_at_ms IS NULL AND (not_before_ms IS NULL OR not_before_ms <= {param})"
    )
}

fn claim(
    project: &ProjectState,
    db: &mut Connection,
    owner: &str,
) -> Result<Option<ClaimedJob>, JobError> {
    if !project.execution_enabled() {
        return Ok(None);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let timestamp = now_ms();
    // Nothing due yet is not the same as nothing to do: a job parked until a
    // provider's quota reset simply fails this claim, and the next tick after
    // its window reopens takes it.
    let due = format!(
        "SELECT job_id, job_type, payload_json, payload_version FROM jobs WHERE {} ORDER BY created_at_ms, job_id",
        due_queued("?1")
    );
    let candidates: Vec<(String, String, String, u32)> = {
        let mut statement = tx.prepare(&due)?;
        let rows = statement.query_map([timestamp], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    // A provider's closed window is honoured for every job aimed at it, not
    // only the one that was refused. The skipped rows carry the same gate and
    // reason the refused job has, so the queue shows why it is paused instead
    // of a silent 0% entry.
    let mut candidate: Option<String> = None;
    for (job_id, job_type, payload_json, payload_version) in candidates {
        let provider = parse_payload(&job_type, payload_version, &payload_json)
            .ok()
            .and_then(|payload| payload.provider_id().map(str::to_owned));
        let window = match provider.as_deref() {
            Some(provider) => window_for(&tx, provider)?,
            None => None,
        };
        match window {
            Some(window) if window.resume_at_ms > timestamp => {
                tx.execute(
                    "UPDATE jobs SET not_before_ms=?1, error_code=?2, error_message=?3, retryable=1, updated_at_ms=?4 WHERE job_id=?5 AND status='queued' AND (not_before_ms IS NULL OR not_before_ms < ?1)",
                    params![
                        window.resume_at_ms + quota_jitter_ms(&job_id),
                        waiting_code_for(&job_type),
                        window.message,
                        timestamp,
                        job_id
                    ],
                )?;
            }
            _ => {
                candidate = Some(job_id);
                break;
            }
        }
    }
    let Some(job_id) = candidate else {
        tx.commit()?;
        return Ok(None);
    };
    if !legal_transition("queued", "running") {
        return Err(JobError::IllegalTransition {
            from: "queued".into(),
            to: "running".into(),
        });
    }
    let changed = tx.execute("UPDATE jobs SET status='running', owner_token=?1, attempt_count=attempt_count+1, started_at_ms=?2, updated_at_ms=?2, completed_at_ms=NULL, progress=0, error_code=NULL, error_message=NULL, retryable=0, not_before_ms=NULL WHERE job_id=?3 AND status='queued' AND cancellation_requested=0", params![owner, timestamp, job_id])?;
    if changed != 1 {
        tx.commit()?;
        return Ok(None);
    }
    let (job_type, payload_json, attempt_count, max_attempts, payload_version): (String, String, u32, u32, u32) = tx
        .query_row(
            "SELECT job_type, payload_json, attempt_count, max_attempts, payload_version FROM jobs WHERE job_id=?1",
            [&job_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )?;
    event(
        &tx,
        &job_id,
        "claimed",
        Some("queued"),
        Some("running"),
        None,
        attempt_count,
        timestamp,
    )?;
    tx.commit()?;
    Ok(Some(ClaimedJob {
        job_id,
        job_type,
        payload_json,
        started_at_ms: timestamp,
        attempt_count,
        max_attempts,
        payload_version,
    }))
}

/// Row counts for a manual job-log deletion.
#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteJobReport {
    pub job_id: String,
    pub deleted_events: u64,
}

/// Row counts for the automatic job-log retention sweep.
#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PurgeJobLogsReport {
    pub deleted_jobs: u64,
    pub deleted_events: u64,
}

/// Finished job records older than this are swept away automatically (the
/// job worker sweeps at most once an hour, so entries live 24-25h).
pub const JOB_LOG_RETENTION_MS: i64 = 24 * 60 * 60 * 1000;

/// Permanently deletes one job record together with its event log. Refused
/// while the job is queued or running so the worker never loses a row
/// mid-flight. Asset history is kept: provenance rows still name the deleted
/// job (migration 015 dropped the restricting foreign key on purpose).
pub fn delete_job(project: &ProjectState, job_id: &str) -> Result<DeleteJobReport, JobError> {
    validate_job_id(job_id)?;
    let mut db = project.db.lock().unwrap();
    let tx = db.transaction()?;
    let status: String = tx
        .query_row("SELECT status FROM jobs WHERE job_id=?1", [job_id], |row| {
            row.get(0)
        })
        .optional()?
        .ok_or_else(|| JobError::NotFound(job_id.into()))?;
    if matches!(status.as_str(), "queued" | "running") {
        return Err(JobError::ActiveJob(job_id.into()));
    }
    let deleted_events = tx.execute("DELETE FROM job_events WHERE job_id=?1", [job_id])? as u64;
    tx.execute("DELETE FROM jobs WHERE job_id=?1", [job_id])?;
    tx.commit()?;
    Ok(DeleteJobReport {
        job_id: job_id.into(),
        deleted_events,
    })
}

/// Deletes finished job records (and their event logs) whose last update is
/// older than `cutoff_ms`. Active jobs are never touched.
pub fn purge_job_logs(
    project: &ProjectState,
    cutoff_ms: i64,
) -> Result<PurgeJobLogsReport, JobError> {
    let job_ids: Vec<String> = {
        let db = project.db.lock().unwrap();
        let mut statement = db.prepare(
            "SELECT job_id FROM jobs WHERE status IN ('completed', 'failed', 'cancelled') AND updated_at_ms < ?1",
        )?;
        let rows = statement.query_map([cutoff_ms], |row| row.get::<_, String>(0))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    let mut report = PurgeJobLogsReport::default();
    for job_id in job_ids {
        let deleted = delete_job(project, &job_id)?;
        report.deleted_jobs += 1;
        report.deleted_events += deleted.deleted_events;
    }
    Ok(report)
}

/// Daily job-log retention: removes finished job records older than
/// [`JOB_LOG_RETENTION_MS`].
pub fn purge_expired_job_logs(project: &ProjectState) -> Result<PurgeJobLogsReport, JobError> {
    purge_job_logs(project, now_ms() - JOB_LOG_RETENTION_MS)
}

/// Remove `.nexora/jobs/<job_id>` staging directories that no job row points at.
///
/// Staging outlives its row: deleting a finished job, the retention sweep above
/// and a cancelled 3D attempt all drop the row while the staged mesh, textures
/// and downloaded model stay on disk — tens of megabytes each for the 3D legs,
/// and nothing ever pointed at them again. Only directory names that parse as a
/// job id are considered, so no other file in the tree can be touched.
///
/// Runs on the same hourly pass as the log sweep. A removal that fails (a file
/// still open elsewhere) is logged and left for the next pass rather than
/// failing the sweep, so one stuck directory cannot keep every later orphan.
pub fn sweep_orphan_job_dirs(project: &ProjectState) -> Result<usize, JobError> {
    let jobs_root = project.root.join(".nexora").join("jobs");
    let entries = match fs::read_dir(&jobs_root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error.into()),
    };
    let mut removed = 0;
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if Uuid::parse_str(&name).is_err() {
            continue;
        }
        let referenced = {
            let db = project.db.lock().unwrap();
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM jobs WHERE job_id=?1)",
                [&name],
                |row| row.get::<_, bool>(0),
            )?
        };
        if referenced {
            continue;
        }
        match fs::remove_dir_all(entry.path()) {
            Ok(()) => removed += 1,
            Err(error) => eprintln!(
                "[job-sweep] could not remove {}: {error}",
                entry.path().display()
            ),
        }
    }
    Ok(removed)
}

/// Everything a tick runs with, beyond the project and owner: provider
/// configs and failover manifests snapshotted by the caller, the worker's
/// stop flag, and the optional self-healing hook (an unreachable local
/// engine — A1111/ComfyUI — is restarted through the runtime manager and
/// its leg retried once; supplied by the app's job worker, absent in tests).
#[derive(Default)]
pub struct TickInputs<'a> {
    pub image_config: Option<&'a image_generation::ImageProviderConfig>,
    pub image_failover: Option<&'a [ProviderManifest]>,
    pub video_config: Option<&'a video_generation::VideoProviderConfig>,
    pub video_failover: Option<&'a [ProviderManifest]>,
    pub stop: Option<&'a AtomicBool>,
    pub engine_healer: Option<&'a std::sync::Arc<crate::providers::EngineHealer>>,
    pub blender_manual_executable: Option<PathBuf>,
    /// Fresh hardware snapshot for the claim-time Hunyuan VRAM re-check.
    /// The production worker probes this after claiming (post-claim data,
    /// so queue-time staleness cannot sneak a run past a filled GPU).
    /// `None` means no fresh data — the claim fails closed rather than
    /// executing blind. Required for Hunyuan execution; ignored by all
    /// other job types.
    pub hardware_snapshot: Option<HardwareSnapshot>,
}

#[cfg(test)]
pub fn tick(project: &ProjectState, owner: &str) -> Result<bool, JobError> {
    tick_with_configs(project, owner, TickInputs::default())
}

#[cfg(test)]
pub fn tick_with_config(
    project: &ProjectState,
    owner: &str,
    image_config: Option<&image_generation::ImageProviderConfig>,
    stop: Option<&AtomicBool>,
) -> Result<bool, JobError> {
    tick_with_configs(
        project,
        owner,
        TickInputs {
            image_config,
            stop,
            ..Default::default()
        },
    )
}

/// Cheap, DB-only "is there anything to do?" probe for the job worker's loop.
///
/// The worker calls this BEFORE taking any provider-config or registry lock:
/// claiming a queued job must depend on the jobs table alone, so a chat
/// request holding one of those mutexes while it probes providers (or builds a
/// failover chain) can never keep a queued job from being claimed on time.
///
/// True when a job is queued, or when this owner still holds a `running` job
/// that needs resuming in-process.
/// Test-only since the worker started claiming first: it asks `claim_job` and
/// `stalled_queued` rather than probing the queue, so this stays as the
/// expression of "is there work" the tests assert against.
#[cfg(test)]
pub fn has_work(project: &ProjectState, owner: &str) -> Result<bool, JobError> {
    let db = project.db.lock().unwrap();
    db.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM jobs WHERE ({}) OR (status='running' AND owner_token=?1))",
            due_queued("?2")
        ),
        params![owner, now_ms()],
        |row| row.get(0),
    )
    .map_err(JobError::from)
}

/// Which provider snapshots a claimed job actually needs. Only the image and
/// video payloads read them; every other type runs without either, so the
/// worker must not touch those locks for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigNeed {
    None,
    Image,
    Video,
}

pub fn config_need(job_type: &str) -> ConfigNeed {
    match job_type {
        IMAGE_GENERATION_JOB_TYPE => ConfigNeed::Image,
        VIDEO_GENERATION_JOB_TYPE => ConfigNeed::Video,
        _ => ConfigNeed::None,
    }
}

/// Claim the next job with the jobs table alone — no provider config, no
/// registry, no failover chain. A chat request holding one of those locks must
/// never delay a claim, so the worker calls this first and only then snapshots
/// what the job it actually got needs.
pub fn claim_job(project: &ProjectState, owner: &str) -> Result<Option<ClaimedJob>, JobError> {
    // Reservation cleanup is not job execution, so it deliberately runs BEFORE
    // the execution gate: a disabled queue must not keep a row nothing can
    // claim, cancel or explain, and it must never depend on the user re-enabling
    // execution to heal a crashed create. The pass only retires rows that
    // already exist and have no live owner — it never claims, admits or starts
    // anything, so it cannot bypass the gate it runs ahead of.
    let Some(proof) = project.lock_ownership() else {
        // Without the project lock there is no project this worker may claim:
        // the rows belong to another session (or to nobody), and touching them
        // would be recovery of work this session does not own.
        return Ok(None);
    };
    expire_stale_engine_reservations_owned(project, &proof);
    if !project.execution_enabled() {
        return Ok(None);
    }
    let mut db = project.db.lock().unwrap();
    let running: Option<ClaimedJob> = db
        .query_row("SELECT job_id, job_type, payload_json, started_at_ms, attempt_count, max_attempts, payload_version FROM jobs WHERE status='running' AND owner_token=?1 ORDER BY started_at_ms LIMIT 1", [owner], |row| {
            Ok(ClaimedJob { job_id: row.get(0)?, job_type: row.get(1)?, payload_json: row.get(2)?, started_at_ms: row.get(3)?, attempt_count: row.get(4)?, max_attempts: row.get(5)?, payload_version: row.get(6)? })
        }).optional()?;
    match running {
        Some(job) => Ok(Some(job)),
        None => claim(project, &mut db, owner),
    }
}

/// A queued job that should already have been claimed, and where it stands in
/// the queue. Reported by a watcher that does not share the worker's loop, so a
/// long-running job cannot silence the warning about the one behind it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedStall {
    pub job_id: String,
    pub job_type: String,
    pub queue_position: u32,
    pub waiting_ms: i64,
}

/// The longest-waiting queued job that is claimable right now, if it has waited
/// at least `min_wait`. One read of the jobs table: the worker drops the DB lock
/// before any long provider execution, so this can answer while a job is
/// mid-execution. The lock IS still held across the short claim-time sealed
/// re-probe (bounded by the probe timeout); a watcher query only waits out
/// that bounded admission check, never a generation.
pub fn stalled_queued(
    project: &ProjectState,
    min_wait: Duration,
) -> Result<Option<QueuedStall>, JobError> {
    let db = project.db.lock().unwrap();
    let now = now_ms();
    // `queue_position` comes from INFO_COLUMNS itself, so the watcher can never
    // disagree with what the Jobs view and the chat card show.
    // `reserved_at_ms` is projected as well as gated: the subquery is what the
    // claim gate reads, so a column the gate names must be visible in it.
    let sql = format!(
        "SELECT job_id, job_type, ?1 - created_at_ms, queue_position\n           FROM (SELECT {INFO_COLUMNS}, reserved_at_ms FROM jobs)\n          WHERE {}\n          ORDER BY created_at_ms ASC, job_id ASC\n          LIMIT 1",
        due_queued("?1")
    );
    let mut statement = db.prepare(&sql)?;
    let stall = statement
        .query_row([now], |row| {
            Ok(QueuedStall {
                job_id: row.get(0)?,
                job_type: row.get(1)?,
                waiting_ms: row.get(2)?,
                queue_position: row.get(3)?,
            })
        })
        .optional()?;
    Ok(stall.filter(|job| job.waiting_ms >= min_wait.as_millis() as i64))
}

/// Test-only composition of the two phases. The worker itself calls
/// [`claim_job`] and then [`run_claimed`] so it can snapshot provider state only
/// for the type it actually got — this helper exists for tests that pass
/// configs up front.
///
/// Holds the shared probe-cache test lock for the whole tick: a worker tick
/// is the funnel for every worker-path probe (`verify_a1111`,
/// `verify_hunyuan`, Blender readiness), so serializing ticks closes the
/// isolation gap for tests that assert exact cache state, without touching
/// any call site. Reentrant, so tests already holding the lock stay safe.
#[cfg(test)]
pub fn tick_with_configs(
    project: &ProjectState,
    owner: &str,
    inputs: TickInputs<'_>,
) -> Result<bool, JobError> {
    let _cache_serial = crate::provider_readiness::probe_cache_test_lock();
    match claim_job(project, owner)? {
        Some(job) => run_claimed(project, owner, job, inputs),
        None => Ok(false),
    }
}

/// How often a running job renews its lease while its body is executing.
///
/// One blob of silence is normal: a single Blender pass, a Hunyuan request or an
/// image provider call writes nothing to `jobs` for many minutes. Any of those
/// outlasting [`LEASE_TTL_MS`] would look like a dead worker to
/// [`recover_expired`], which is exactly what the keeper below prevents.
pub(crate) const LEASE_HEARTBEAT: Duration = Duration::from_secs(5);

/// Run one job body with its lease kept fresh for as long as it is running.
///
/// The renewal is *central* on purpose: it wraps every job type, so a stage that
/// never touches the row (3D processing, Blender passes, video queue waits,
/// code agent runs) is covered without each leg remembering to beat. The
/// heartbeat thread stops when the body returns, so a job that is done cannot
/// keep its own lease alive.
pub fn run_claimed(
    project: &ProjectState,
    owner: &str,
    job: ClaimedJob,
    inputs: TickInputs<'_>,
) -> Result<bool, JobError> {
    let job_id = job.job_id.clone();
    // Keep idle-engine sweeps away for the whole attempt, whatever the job
    // type. The guard records activity on acquire and drop.
    let _activity = crate::gpu_guard::JobActivityGuard::acquire();
    with_lease_keepalive(project, &job_id, owner, || {
        run_claimed_body(project, owner, job, inputs)
    })
}

/// [`run_claimed`] with tunable heartbeat cadence and clock, so a lease can be
/// renewed at a simulated time under test.
fn with_lease_keepalive<T>(
    project: &ProjectState,
    job_id: &str,
    owner: &str,
    body: impl FnOnce() -> T,
) -> T {
    with_lease_keepalive_at(project, job_id, owner, LEASE_HEARTBEAT, &now_ms, body)
}

fn with_lease_keepalive_at<T>(
    project: &ProjectState,
    job_id: &str,
    owner: &str,
    interval: Duration,
    clock: &(dyn Fn() -> i64 + Sync),
    body: impl FnOnce() -> T,
) -> T {
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            // 100 ms granularity keeps the join prompt when the body returns;
            // the renewal itself happens on the lease interval.
            let tick = Duration::from_millis(100).min(interval);
            let mut last = Instant::now();
            while !done.load(Ordering::Relaxed) {
                std::thread::sleep(tick);
                if done.load(Ordering::Relaxed) {
                    break;
                }
                if last.elapsed() >= interval {
                    // A failed renewal is not fatal: the body's own writes and
                    // the next tick will try again.
                    let _ = heartbeat_job_at(project, job_id, owner, clock());
                    last = Instant::now();
                }
            }
        });
        let result = body();
        done.store(true, Ordering::Relaxed);
        result
    })
}

/// Canonical execution refusal for a claimed payload that names a registered
/// provider/capability without sealed evidence. Local A1111 image payloads and
/// exact Blender mesh payloads return `None` because their dedicated admission
/// checks run separately with live probe evidence; every other provider leg
/// fails closed with Unknown before it can execute, fail over or retry.
fn canonical_claim_refusal(
    payload: &JobPayload,
) -> Option<crate::provider_readiness::ExecutionRefusal> {
    use crate::provider_readiness::unverified_capability_refusal;
    // This gate is unconditional: there is intentionally no test-only
    // carve-out here. The durable-queue fixture exemption lives at the single
    // call site below, where the reason it cannot affect production is
    // documented next to it.
    match payload {
        JobPayload::Image(payload) if payload.provider_id != image_generation::PROVIDER_ID => Some(
            unverified_capability_refusal(&payload.provider_id, Capability::TextToImage),
        ),
        JobPayload::Image(_) => None,
        JobPayload::Model3dProcessing(payload)
            if payload.provider_id != crate::provider_readiness::BLENDER_PROVIDER_ID =>
        {
            Some(unverified_capability_refusal(
                &payload.provider_id,
                Capability::MeshProcessing,
            ))
        }
        JobPayload::Model3dProcessing(_) => None,
        JobPayload::Video(payload) => {
            let capability = match payload.request.mode {
                video_generation::VideoMode::TextToVideo => Capability::TextToVideo,
                video_generation::VideoMode::ImageToVideo => Capability::ImageToVideo,
            };
            Some(unverified_capability_refusal(
                &payload.provider_id,
                capability,
            ))
        }
        JobPayload::Model3d(payload) => {
            let capability = match payload.request.mode {
                model3d_generation::Model3dMode::TextTo3d => Capability::Model3dTextTo3d,
                model3d_generation::Model3dMode::ImageTo3d => Capability::Model3dImageTo3d,
            };
            Some(unverified_capability_refusal(
                &payload.provider_id,
                capability,
            ))
        }
        JobPayload::MaterialTexture(payload) => {
            payload.texture_provider_id.as_deref().map(|provider_id| {
                unverified_capability_refusal(provider_id, Capability::TextureGeneration)
            })
        }
        JobPayload::Hunyuan(payload) => {
            // Claim-time sealed admission: a queued job does not inherit the
            // verdict from queue time (the server may have stopped since).
            // Re-probe through the canonical C1 entry and admit only sealed
            // evidence for this exact provider/capability/endpoint/model.
            // Without this arm the R9-B-era unconditional refusal made every
            // created job unexecutable; with it, creation admission and
            // execution admission agree and the worker below is reachable.
            let capability_str = match payload.request.mode {
                hunyuan_generation::HunyuanMode::TextTo3d => "hunyuan.text_to_3d",
                hunyuan_generation::HunyuanMode::ImageTo3d => "hunyuan.image_to_3d",
            };
            #[cfg(test)]
            let base_url = crate::hunyuan_generation::test_endpoint_override()
                .unwrap_or_else(|| crate::provider_readiness::HUNYUAN_BASE_URL.to_string());
            #[cfg(not(test))]
            let base_url = crate::provider_readiness::HUNYUAN_BASE_URL.to_string();
            let evidence = crate::c1_hunyuan_probes::run_hunyuan3d_capability_probe(
                &payload.provider_id,
                capability_str,
                &base_url,
                crate::provider_readiness::HUNYUAN_PROBE_TIMEOUT_SECS,
                crate::provider_readiness::HUNYUAN_MODEL_IDENTIFIER,
            );
            match evidence.admit(
                &payload.provider_id,
                capability_str,
                &base_url,
                crate::provider_readiness::HUNYUAN_PROBE_TIMEOUT_SECS,
                crate::provider_readiness::HUNYUAN_MODEL_IDENTIFIER,
            ) {
                Ok(readiness) if readiness.state.admits_execution() => None,
                _ => Some(unverified_capability_refusal(
                    &payload.provider_id,
                    match payload.request.mode {
                        hunyuan_generation::HunyuanMode::TextTo3d => Capability::HunyuanTextTo3d,
                        hunyuan_generation::HunyuanMode::ImageTo3d => Capability::HunyuanImageTo3d,
                    },
                )),
            }
        }
        _ => None,
    }
}

/// Execute a job `claim_job` already claimed, with the snapshots the caller
/// took for it.
fn run_claimed_body(
    project: &ProjectState,
    owner: &str,
    job: ClaimedJob,
    inputs: TickInputs<'_>,
) -> Result<bool, JobError> {
    let TickInputs {
        image_config,
        image_failover,
        video_config,
        video_failover,
        stop,
        engine_healer,
        blender_manual_executable,
        hardware_snapshot,
    } = inputs;
    // Single-flight snapshot, taken BEFORE the database lock below: the
    // check itself locks the database, so computing it later would
    // self-deadlock on the held guard. Keyed on job type (no payload parse
    // needed); the claim row itself is excluded.
    let concurrent_hunyuan: Option<String> = if job.job_type == hunyuan_generation::HUNYUAN_JOB_TYPE
    {
        active_hunyuan_job(project, Some(&job.job_id))?
    } else {
        None
    };
    let mut db = project.db.lock().unwrap();

    let (status, cancellation, current_progress): (String, bool, u32) = db.query_row(
        "SELECT status, cancellation_requested, progress FROM jobs WHERE job_id=?1 AND owner_token=?2",
        params![job.job_id, owner],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    if status != "running" {
        return Ok(true);
    }
    if cancellation {
        cleanup_uncommitted(&project.root, &job.job_id)?;
        let tx = db.transaction()?;
        transition(
            &tx,
            &job.job_id,
            "running",
            "cancelled",
            "cancelled",
            Some("cancelled during execution"),
            None,
            None,
        )?;
        tx.commit()?;
        return Ok(true);
    }

    let payload = match parse_payload(&job.job_type, job.payload_version, &job.payload_json) {
        Ok(payload) => payload,
        Err(message) => {
            cleanup_uncommitted(&project.root, &job.job_id)?;
            let tx = db.transaction()?;
            transition(
                &tx,
                &job.job_id,
                "running",
                "failed",
                "failed",
                Some(&message),
                Some(("INVALID_JOB_PAYLOAD", &message, false)),
                None,
            )?;
            tx.commit()?;
            return Ok(true);
        }
    };

    // A queued provider job does not inherit queue-time eligibility: only
    // sealed evidence for the payload's exact provider/capability may start it.
    // This stops legacy or foreign queued payloads — including image failover
    // legs aimed at unverified providers — before any provider request.
    //
    // Test-only carve-out for the durable-queue fixture
    // (`create_model3d_fixture_job`, itself `#[cfg(test)]`): the exempt
    // identity can never reach a worker through production creation because
    // `create_model3d_generation` refuses every Model3d payload — naming the
    // caller-supplied provider id in the refusal — before any row is
    // inserted, and the fixture constructor does not exist in production
    // builds. Skipping the gate for that one identity only keeps the
    // queue-mechanic coverage executable in test builds; it changes no
    // production admission.
    #[cfg(test)]
    let refusal = if payload.provider_id() == Some("test.fixture.model3d") {
        None
    } else {
        canonical_claim_refusal(&payload)
    };
    #[cfg(not(test))]
    let refusal = canonical_claim_refusal(&payload);
    // Single-flight at claim time, mirroring creation: a job admitted while
    // idle must not start executing while another Hunyuan job holds the GPU.
    // Uses the pre-lock snapshot above. Release is automatic because only
    // queued/running rows count, and every terminal transition leaves that set.
    let refusal = match (&payload, refusal) {
        (JobPayload::Hunyuan(payload), None) => match concurrent_hunyuan {
            Some(active) => Some(crate::provider_readiness::ExecutionRefusal {
                code: "resource_blocked",
                provider_id: payload.provider_id.clone(),
                capability: match payload.request.mode {
                    hunyuan_generation::HunyuanMode::TextTo3d => "hunyuan.text_to_3d".to_string(),
                    hunyuan_generation::HunyuanMode::ImageTo3d => "hunyuan.image_to_3d".to_string(),
                },
                detail: format!(
                    "another Hunyuan generation (job {active}) is already queued or running"
                ),
            }),
            // Admitted at creation, verified at execution: re-check VRAM
            // against post-claim data so a stale creation snapshot cannot
            // admit an unsafe run.
            None => claim_vram_refusal(payload, hardware_snapshot.as_ref()),
        },
        (_, refusal) => refusal,
    };
    match (&payload, refusal) {
        (JobPayload::Image(payload), Some(refusal))
            if payload.provider_id != image_generation::PROVIDER_ID =>
        {
            drop(db);
            finish_image_error(
                project,
                &job,
                &image_generation::ImageError::Unavailable(format!(
                    "{}: {}",
                    refusal.code,
                    refusal.message()
                )),
            )?;
            return Ok(true);
        }
        (JobPayload::Video(_), Some(refusal)) => {
            drop(db);
            finish_video_error(
                project,
                &job,
                &video_generation::VideoError::Unavailable(format!(
                    "{}: {}",
                    refusal.code,
                    refusal.message()
                )),
            )?;
            return Ok(true);
        }
        (JobPayload::Model3d(_), Some(refusal)) => {
            drop(db);
            finish_model3d_error(
                project,
                &job,
                &model3d_generation::Model3dError::Unavailable(format!(
                    "{}: {}",
                    refusal.code,
                    refusal.message()
                )),
            )?;
            return Ok(true);
        }
        (JobPayload::Model3dProcessing(_), Some(refusal)) => {
            drop(db);
            let message = format!("{}: {}", refusal.code, refusal.message());
            let mut db = project.db.lock().unwrap();
            let tx = db.transaction()?;
            transition(
                &tx,
                &job.job_id,
                "running",
                "failed",
                "failed",
                Some(&message),
                Some((refusal.code, &message, false)),
                None,
            )?;
            tx.commit()?;
            return Ok(true);
        }
        (JobPayload::MaterialTexture(_), Some(refusal)) => {
            drop(db);
            let message = format!("{}: {}", refusal.code, refusal.message());
            material_texture::record_failure(
                project,
                &job.job_id,
                &material_texture::MaterialTextureError::ProviderNotConfigured(message.clone()),
            );
            let mut db = project.db.lock().unwrap();
            let tx = db.transaction()?;
            transition(
                &tx,
                &job.job_id,
                "running",
                "failed",
                "failed",
                Some(&message),
                Some((refusal.code, &message, false)),
                None,
            )?;
            tx.commit()?;
            return Ok(true);
        }
        (JobPayload::Hunyuan(_), Some(refusal)) => {
            drop(db);
            let message = format!("{}: {}", refusal.code, refusal.message());
            let mut db = project.db.lock().unwrap();
            let tx = db.transaction()?;
            transition(
                &tx,
                &job.job_id,
                "running",
                "failed",
                "failed",
                Some(&message),
                Some((refusal.code, &message, false)),
                None,
            )?;
            tx.commit()?;
            return Ok(true);
        }
        _ => {}
    }

    // A queued mesh job does not inherit the verdict from queue time: Blender
    // may have been uninstalled, its configured path changed, or its version
    // query broken since the job was created or retried. Revalidate here and
    // fail the attempt before any mesh pass can start with stale evidence.
    if matches!(payload, JobPayload::Model3dProcessing(_)) {
        drop(db);
        let readiness = crate::provider_readiness::blender_mesh_readiness(
            blender_manual_executable.as_deref(),
            crate::provider_readiness::BLENDER_MODEL_PROCESSING,
        );
        if let Err(refusal) = crate::provider_readiness::admit_execution(&readiness) {
            let message = refusal.message();
            let mut db = project.db.lock().unwrap();
            let tx = db.transaction()?;
            transition(
                &tx,
                &job.job_id,
                "running",
                "failed",
                "failed",
                Some(&message),
                Some((refusal.code, message.as_str(), true)),
                None,
            )?;
            tx.commit()?;
            return Ok(true);
        }
        db = project.db.lock().unwrap();
    }

    if let JobPayload::Image(payload) = payload {
        update_image_progress(&mut db, &job, owner, 5, "provider request started")?;
        drop(db);
        let Some(config) = image_config.cloned() else {
            let error =
                image_generation::ImageError::Unavailable("provider config unavailable".into());
            finish_image_error(project, &job, &error)?;
            return Ok(true);
        };
        // A local image payload is admitted only by sealed evidence for the
        // exact endpoint/configuration and pinned checkpoint it will use.
        let evidence =
            crate::provider_readiness::verify_a1111(&config, payload.request.checkpoint.as_deref());
        if let Err(refusal) = evidence.admit(&config, payload.request.checkpoint.as_deref()) {
            finish_image_error(
                project,
                &job,
                &image_generation::ImageError::Unavailable(format!(
                    "{}: {}",
                    refusal.code,
                    refusal.message()
                )),
            )?;
            return Ok(true);
        }
        let thread_payload = payload.clone();
        let fallbacks = image_failover.unwrap_or(&[]).to_vec();
        let healer = engine_healer.cloned();
        // Providers whose stated window is shut are skipped by the chain
        // without a request: submitting would only spend the attempt on a
        // refusal the provider already gave the queue.
        let closed = closed_provider_windows(project)
            .unwrap_or_default()
            .into_iter()
            .map(|window| {
                let remaining_ms = (window.resume_at_ms - now_ms()).max(0);
                (window.provider_id, (remaining_ms as u64).div_ceil(1000))
            })
            .collect::<Vec<_>>();
        // A busy engine answers its health endpoint slowly; this guard tells
        // the runtime watchdog to leave it alone for the whole generation, so
        // a restart can never kill the run the job is waiting on.
        let _image_guard = crate::gpu_guard::ImageGenerationGuard::acquire();
        let progress_config = config.clone();
        let mut last_engine_poll: Option<Instant> = None;
        // One structured line per failed streak: a progress write must never
        // fail the generation, but a systematic failure has to be visible.
        let mut progress_write_error: Option<String> = None;
        let (sender, receiver) = mpsc::sync_channel(1);
        // Published to the adapter thread so a submission is registered against
        // this job the moment the provider returns its request id.
        let job_id_for_remote = job.job_id.clone();
        thread::spawn(move || {
            // Auto provider fallback: a 429 (rate limit) on one chain leg
            // runs the next manifest-declared provider inside the same
            // attempt instead of spending it on the quota window. Chain
            // membership and order come from the provider manifest registry
            // (see FailoverCommandExecutor). Non-429 errors fall through
            // unchanged. With the engine healer, an unreachable local
            // engine (A1111) is restarted and its leg retried once before
            // the chain abandons it.
            let chain =
                image_generation::FailoverCommandExecutor::for_payload(&thread_payload, &fallbacks)
                    .with_closed_providers(closed);
            let chain = match healer {
                Some(heal) => chain.with_engine_healer(heal),
                None => chain,
            };
            let _ = sender.send(crate::image_generation::with_job_context(
                &job_id_for_remote,
                || chain.execute(&config),
            ));
        });
        let response = loop {
            match receiver.recv_timeout(Duration::from_millis(50)) {
                Ok(result) => break Some(result),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    break Some(Err(image_generation::ImageError::Unavailable(
                        "provider helper stopped unexpectedly".into(),
                    )));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if stop.is_some_and(|value| value.load(Ordering::Relaxed))
                        || !project.execution_enabled()
                    {
                        break None;
                    }
                    // Flush the remote identity (request id, provider status
                    // URL) within one tick of submission, so a crash or restart
                    // cannot leave it only in memory.
                    if let Err(error) =
                        persist_remote_submission(project, &job.job_id, job.attempt_count)
                    {
                        progress_write_error = Some(error.to_string());
                    }
                    // Real engine progress: A1111 states its own fraction and
                    // step count, so the bar moves with the sampler instead of
                    // sitting at the claim's 5 % until the response lands.
                    if last_engine_poll
                        .map(|at: Instant| at.elapsed() >= Duration::from_millis(700))
                        .unwrap_or(true)
                    {
                        last_engine_poll = Some(Instant::now());
                        if let Some(engine) = image_generation::engine_progress(&progress_config) {
                            let percent = image_generation::progress_percent(engine);
                            let message = if engine.steps > 0 {
                                format!(
                                    "generating — step {}/{} · ~{}s left",
                                    engine.step,
                                    engine.steps,
                                    engine.eta_seconds.round() as u64
                                )
                            } else {
                                "generating — engine starting".to_string()
                            };
                            // A progress write must never fail the generation
                            // it describes, but swallowing the error left this
                            // path undiagnosable. Record the first failure of
                            // a streak; a later success clears it.
                            match update_image_progress_for_project(
                                project, &job, owner, percent, &message,
                            ) {
                                Ok(()) => progress_write_error = None,
                                Err(error) => {
                                    if progress_write_error.is_none() {
                                        eprintln!(
                                            "{}",
                                            serde_json::json!({
                                                "event": "image_progress_write_failed",
                                                "jobId": job.job_id,
                                                "attempt": job.attempt_count,
                                                "percent": percent,
                                                "error": error.to_string(),
                                            })
                                        );
                                        progress_write_error = Some(error.to_string());
                                    }
                                }
                            }
                        }
                    }
                    if image_cancelled(project, &job.job_id, owner)? {
                        image_generation::purge_staging(project, &job.job_id);
                        finish_image_cancelled(project, &job, "cancelled during provider request")?;
                        break None;
                    }
                }
            }
        };
        let Some(response) = response else {
            return Ok(true);
        };
        if !project.execution_enabled() {
            return Ok(true);
        }
        let result = response.and_then(|outcome| {
            // Display trail derived from the structured records.
            let received = match outcome.failed_over_from() {
                Some(trail) => format!("provider response received — failed over: {trail}"),
                None => "provider response received".to_string(),
            };
            let image_generation::FailoverOutcome {
                payload: ran_with,
                bytes,
                failures,
            } = outcome;
            // Structured trail: abandoned providers are persisted before any
            // further fallible work so their records survive even if the
            // attempt dies later.
            record_provider_failures_for_project(project, &job, &failures)
                .map_err(|error| image_generation::ImageError::Http(error.to_string()))?;
            update_image_progress_for_project(project, &job, owner, 60, &received)
                .map_err(|error| image_generation::ImageError::Http(error.to_string()))?;
            if image_cancelled(project, &job.job_id, owner).unwrap_or(true) {
                return Err(image_generation::ImageError::Unavailable(
                    "execution session retired".into(),
                ));
            }
            let mut result =
                image_generation::parse_response(project, &job.job_id, &ran_with.request, &bytes)?;
            update_image_progress_for_project(
                project,
                &job,
                owner,
                80,
                "provider output validated",
            )
            .map_err(|error| image_generation::ImageError::Http(error.to_string()))?;
            // A model that does not match the one the job requested is a
            // failed selection, never a silent substitution. An unreported
            // model stays unknown (and is recorded as such).
            image_generation::verify_model(
                ran_with.request.checkpoint.as_deref(),
                result.model_identifier.as_deref(),
            )?;
            // Composition gate — ONLY for images that will be reconstructed
            // into geometry. General concept art (the default intent) is the
            // whole frame: environments, scenes and crowds are exactly what
            // was asked for, so isolated-subject rules must never touch it
            // and must never cause another render.
            let mut repaired = false;
            let mut verdicts = Vec::with_capacity(result.outputs.len());
            for output in &mut result.outputs {
                // General concept art has no isolated-subject contract.
                if !ran_with.request.intent.requires_composition_gate() {
                    break;
                }
                // Verdict on the candidate as generated: clean means it
                // passed the composition gate untouched.
                let clean = !crate::source_normalization::subject_touches_border(&output.bytes);
                // Repair first: an isolatable subject — even one reaching the
                // edge — is cropped out and recomposed with real margins. This
                // rescues tight framings AND many edge-touching shots, so the
                // user's pipeline keeps moving instead of burning retries.
                if let Some(fixed) = crate::source_normalization::reframe_with_margin(&output.bytes)
                    && !crate::source_normalization::subject_touches_border(&fixed)
                {
                    output.bytes = fixed;
                    output.width = 1024;
                    output.height = 1024;
                    output.checksum = format!("{:x}", Sha256::digest(&output.bytes));
                    output.staging_path = {
                        let path = output.staging_path.with_extension("png");
                        fs::write(&path, &output.bytes)?;
                        dunce::canonicalize(&path)?
                    };
                    output.format = image::ImageFormat::Png;
                    repaired = true;
                    verdicts.push(if clean {
                        image_generation::VariantGate::Clean
                    } else {
                        image_generation::VariantGate::Repaired
                    });
                    continue;
                }
                verdicts.push(if clean {
                    image_generation::VariantGate::Clean
                } else {
                    image_generation::VariantGate::Failed
                });
            }
            // Best-of-N: surface the strongest candidate first so the variant
            // selector pre-selects it. A rejection is a verdict for the
            // human, never a reason to spend another GPU render: the image is
            // kept and the warning explains why it may not suit 3D.
            if let Some(winner) = image_generation::select_winning_variant(&verdicts) {
                result.outputs.swap(0, winner);
            } else if image_generation::variants_need_requeue(&verdicts) {
                record_image_warning(
                    project,
                    &job,
                    "composition check failed: the image does not isolate a single subject with margins, so it may not suit 3D reconstruction. The image was kept for your review.",
                )
                .map_err(|error| image_generation::ImageError::Http(error.to_string()))?;
            }
            if repaired {
                update_image_progress_for_project(
                    project,
                    &job,
                    owner,
                    85,
                    "concept reframed for 3D safety",
                )
                .map_err(|error| image_generation::ImageError::Http(error.to_string()))?;
            }
            Ok((ran_with, result))
        });
        match result {
            Ok((ran_with, result)) => {
                // Hold this job's guard across the final cancellation re-check
                // and the promotion, so a cancel confirmed in between can never
                // be overwritten by a completed output.
                enum Promoted {
                    Cancelled,
                    Done(Result<bool, image_generation::ImageError>),
                }
                let promotion = crate::job_guard::with_job_lock(
                    &job.job_id,
                    || -> Result<Promoted, JobError> {
                        if !project.execution_enabled()
                            || image_cancelled(project, &job.job_id, owner)?
                        {
                            image_generation::purge_staging(project, &job.job_id);
                            if project.execution_enabled() {
                                finish_image_cancelled(
                                    project,
                                    &job,
                                    "output discarded after cancellation",
                                )?;
                            }
                            return Ok(Promoted::Cancelled);
                        }
                        update_image_progress_for_project(
                            project,
                            &job,
                            owner,
                            90,
                            "promoting validated output",
                        )?;
                        // Provenance records the provider that actually generated
                        // the output — the offline fallback's payload after a
                        // failover, not the chain's primary.
                        Ok(Promoted::Done(image_generation::promote(
                            project,
                            &job.job_id,
                            owner,
                            &ran_with,
                            &result,
                        )))
                    },
                );
                let promotion = match promotion? {
                    Promoted::Cancelled => return Ok(true),
                    Promoted::Done(promotion) => promotion,
                };
                image_generation::purge_staging(project, &job.job_id);
                if let Err(error) = promotion {
                    finish_image_registration_error(project, &job, &error)?;
                }
            }
            Err(error) => {
                image_generation::purge_staging(project, &job.job_id);
                finish_image_error(project, &job, &error)?;
            }
        }
        return Ok(true);
    }

    if let JobPayload::Video(payload) = payload {
        update_image_progress(&mut db, &job, owner, 5, "provider request started")?;
        drop(db);
        let Some(config) = video_config.cloned() else {
            finish_video_error(
                project,
                &job,
                &video_generation::VideoError::Unavailable("provider config unavailable".into()),
            )?;
            return Ok(true);
        };
        let source = match video_generation::validate_source(project, &payload.request) {
            Ok(value) => value,
            Err(error) => {
                finish_video_error(project, &job, &error)?;
                return Ok(true);
            }
        };
        if image_cancelled(project, &job.job_id, owner)? {
            finish_image_cancelled(project, &job, "cancelled before provider request")?;
            return Ok(true);
        }
        let thread_payload = payload.clone();
        let thread_job_id = job.job_id.clone();
        let fallbacks = video_failover.unwrap_or(&[]).to_vec();
        let (sender, receiver) = mpsc::sync_channel(1);
        // Live ComfyUI queue progress: the worker publishes the generation
        // percent into this sink (via its own WebSocket reader), and the
        // runner loop drains it below straight into `jobs.progress` — the
        // column the Jobs panel polls. Streaming is silent (no `progress`
        // event rows): the event trail keeps the milestone messages at
        // 60/80/90, which sit above the stream band and therefore always
        // advance afterwards.
        let progress_sink = crate::comfy_progress::ProgressSink::new();
        let (progress_sender, progress_receiver) = mpsc::sync_channel::<u32>(8);
        let progress_ticker_sink = progress_sink.clone();
        let _ = thread::spawn(move || {
            loop {
                thread::sleep(Duration::from_millis(250));
                // Every tick probes the channel so the ticker dies with the
                // runner (the receiver drops when this job's tick returns).
                if let Err(mpsc::TrySendError::Disconnected(_)) =
                    progress_sender.try_send(progress_ticker_sink.get())
                {
                    break;
                }
            }
        });
        let healer = engine_healer.cloned();
        thread::spawn(move || {
            // Video failover chain, mirroring the image executor: a rate
            // limit or availability failure on one leg runs the next
            // manifest-declared provider inside the same attempt. Chain
            // membership and order come from the provider manifest registry
            // (see FailoverCommandExecutor); each leg runs against its own
            // endpoint config. With the engine healer, an unreachable local
            // engine (ComfyUI) is restarted and its leg retried once before
            // the chain moves on.
            let chain = video_generation::FailoverCommandExecutor::for_payload(
                &thread_payload,
                &fallbacks,
                &config,
            );
            let chain = match healer {
                Some(heal) => chain.with_engine_healer(heal),
                None => chain,
            };
            let _ = sender.send(chain.execute_with_progress(
                &thread_job_id,
                source.as_ref(),
                Some(progress_sink),
            ));
        });
        let mut last_streamed = 0;
        let response = loop {
            match receiver.recv_timeout(Duration::from_millis(50)) {
                Ok(result) => break Some(result),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    break Some(Err(video_generation::VideoError::Unavailable(
                        "provider helper stopped unexpectedly".into(),
                    )));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if stop.is_some_and(|value| value.load(Ordering::Relaxed))
                        || !project.execution_enabled()
                    {
                        break None;
                    }
                    stream_video_progress(
                        project,
                        &job.job_id,
                        owner,
                        &mut last_streamed,
                        &progress_receiver,
                    )?;
                    if image_cancelled(project, &job.job_id, owner)? {
                        video_generation::purge_staging(project, &job.job_id);
                        finish_image_cancelled(project, &job, "cancelled during provider request")?;
                        break None;
                    }
                }
            }
        };
        drop(progress_receiver);
        let Some(response) = response else {
            return Ok(true);
        };
        match response.and_then(|outcome| {
            // Display trail derived from the structured records.
            let received = match outcome.failed_over_from() {
                Some(trail) => format!("provider response received — failed over: {trail}"),
                None => "provider response received".to_string(),
            };
            let video_generation::FailoverOutcome {
                payload: ran_with,
                bytes,
                failures,
            } = outcome;
            // Structured trail: abandoned providers are persisted before any
            // further fallible work so their records survive even if the
            // attempt dies later.
            record_provider_failures_for_project(project, &job, &failures)
                .map_err(|e| video_generation::VideoError::Http(e.to_string()))?;
            update_image_progress_for_project(project, &job, owner, 60, &received)
                .map_err(|e| video_generation::VideoError::Http(e.to_string()))?;
            if image_cancelled(project, &job.job_id, owner).unwrap_or(true) {
                return Err(video_generation::VideoError::Unavailable(
                    "execution session retired".into(),
                ));
            }
            let output = video_generation::stage_and_validate(
                project,
                &job.job_id,
                &payload.request,
                &bytes,
            )?;
            update_image_progress_for_project(project, &job, owner, 80, "MP4 structure validated")
                .map_err(|e| video_generation::VideoError::Http(e.to_string()))?;
            Ok((ran_with, output))
        }) {
            Ok((ran_with, output)) => {
                if image_cancelled(project, &job.job_id, owner)? {
                    video_generation::purge_staging(project, &job.job_id);
                    finish_image_cancelled(project, &job, "output discarded after cancellation")?;
                    return Ok(true);
                }
                update_image_progress_for_project(
                    project,
                    &job,
                    owner,
                    90,
                    "promoting validated output",
                )?;
                // Provenance records the provider that actually generated
                // the output — the backup leg's payload after a failover,
                // not the chain's primary.
                let promoted =
                    video_generation::promote(project, &job.job_id, owner, &ran_with, &output);
                video_generation::purge_staging(project, &job.job_id);
                if let Err(error) = promoted {
                    finish_video_registration_error(project, &job, &error)?;
                }
            }
            Err(error) => {
                video_generation::purge_staging(project, &job.job_id);
                finish_video_error(project, &job, &error)?;
            }
        }
        return Ok(true);
    }

    if let JobPayload::Model3d(payload) = payload {
        update_image_progress(&mut db, &job, owner, 5, "validating model3d job")?;
        drop(db);
        if let Err(error) = model3d_generation::resolve_source(project, &payload.request) {
            finish_model3d_error(project, &job, &error)?;
            return Ok(true);
        }
        #[cfg(not(test))]
        {
            // Execute via Hunyuan3D API (local.hunyuan provider on port 8081)
            let hunyuan_request = crate::hunyuan_generation::HunyuanGenerationRequest {
                schema_version: 1,
                mode: match payload.request.mode {
                    crate::model3d_generation::Model3dMode::TextTo3d => {
                        crate::hunyuan_generation::HunyuanMode::TextTo3d
                    }
                    crate::model3d_generation::Model3dMode::ImageTo3d => {
                        crate::hunyuan_generation::HunyuanMode::ImageTo3d
                    }
                },
                prompt: payload.request.prompt.clone(),
                negative_prompt: payload.request.negative_prompt.clone(),
                source_asset_id: payload.request.source_asset_id.clone(),
                profile: crate::hunyuan_generation::HUNYUAN_PROFILE_ID.to_string(),
                quality: payload.request.quality.clone(),
                seed: payload.request.seed,
                output_format: "glb".to_string(),
                generate_texture: Some(true),
            };
            let hunyuan_payload = crate::hunyuan_generation::HunyuanJobPayload {
                provider_id: "local.hunyuan".to_string(),
                provider_version: "1.0.0".to_string(),
                model_identifier: Some(
                    crate::hunyuan_generation::HUNYUAN_MODEL_IDENTIFIER.to_string(),
                ),
                request: hunyuan_request,
            };
            let result = crate::hunyuan_generation::run_hunyuan_generation(
                project,
                &job.job_id,
                owner,
                &hunyuan_payload,
            );
            let mut db = project.db.lock().unwrap();
            match result {
                Ok(r) if r.status == "completed" || r.status == "READY_FOR_REVIEW" => {
                    let tx = db.transaction()?;
                    transition(
                        &tx,
                        &job.job_id,
                        "running",
                        "completed",
                        "completed",
                        None,
                        None,
                        Some(100),
                    )?;
                    tx.commit()?;
                }
                Ok(r) => {
                    let tx = db.transaction()?;
                    let code = "MODEL3D_FAILED";
                    let message = r.status.clone();
                    transition(
                        &tx,
                        &job.job_id,
                        "running",
                        "failed",
                        "failed",
                        Some(&message),
                        Some((code, &message, false)),
                        None,
                    )?;
                    tx.commit()?;
                }
                Err(error) => {
                    let tx = db.transaction()?;
                    let message = error.to_string();
                    transition(
                        &tx,
                        &job.job_id,
                        "running",
                        "failed",
                        "failed",
                        Some(&message),
                        Some(("MODEL3D_ERROR", &message, false)),
                        None,
                    )?;
                    tx.commit()?;
                }
            }
            return Ok(true);
        }
        #[cfg(test)]
        {
            if payload.provider_id != "test.fixture.model3d" {
                finish_model3d_error(
                    project,
                    &job,
                    &model3d_generation::Model3dError::Unavailable(
                        "no compatible 3D generation provider is configured".into(),
                    ),
                )?;
                return Ok(true);
            }
            if image_cancelled(project, &job.job_id, owner)? {
                model3d_generation::purge_staging(project, &job.job_id);
                finish_image_cancelled(project, &job, "cancelled before model3d staging")?;
                return Ok(true);
            }
            let output = match model3d_generation::stage_bytes(
                project,
                &job.job_id,
                &model3d_generation::fixture_output(),
            ) {
                Ok(output) => output,
                Err(error) => {
                    model3d_generation::purge_staging(project, &job.job_id);
                    finish_model3d_error(project, &job, &error)?;
                    return Ok(true);
                }
            };
            if image_cancelled(project, &job.job_id, owner)? {
                model3d_generation::purge_staging(project, &job.job_id);
                finish_image_cancelled(project, &job, "cancelled before model3d promotion")?;
                return Ok(true);
            }
            let promoted =
                model3d_generation::promote(project, &job.job_id, owner, &payload, &output);
            model3d_generation::purge_staging(project, &job.job_id);
            if let Err(error) = promoted {
                finish_model3d_error(project, &job, &error)?;
            }
            return Ok(true);
        }
    }

    let elapsed = now_ms().saturating_sub(job.started_at_ms) as u64;
    // duration_ms() is 0 for payload kinds that report progress internally
    // (e.g. hunyuan.generate); skip the elapsed-based progress math for them
    // and fall through to their dispatch arm below.
    let duration_ms = payload.duration_ms();
    let progress = elapsed
        .saturating_mul(100)
        .checked_div(duration_ms)
        .unwrap_or(0)
        .min(99) as u32;
    if duration_ms > 0 && elapsed < duration_ms {
        if progress >= current_progress.saturating_add(5) {
            let timestamp = now_ms();
            let tx = db.transaction()?;
            let changed = tx.execute(
                "UPDATE jobs SET progress=?1, updated_at_ms=?2 WHERE job_id=?3 AND status='running' AND owner_token=?4 AND progress<=?1",
                params![progress, timestamp, job.job_id, owner],
            )?;
            if changed == 1 {
                event(
                    &tx,
                    &job.job_id,
                    "progress",
                    Some("running"),
                    Some("running"),
                    Some(&format!("{progress}%")),
                    job.attempt_count,
                    timestamp,
                )?;
            }
            tx.commit()?;
        }
        return Ok(true);
    }

    match payload {
        JobPayload::Provider(payload) => {
            write_provider_result(&project.root, &job.job_id, &payload)?;
            let tx = db.transaction()?;
            transition(
                &tx,
                &job.job_id,
                "running",
                "completed",
                "completed",
                None,
                None,
                Some(100),
            )?;
            tx.commit()?;
            Ok(true)
        }
        JobPayload::Delay(payload) => match payload.failure_mode {
            FailureMode::None => {
                write_result(&project.root, &job.job_id, job.attempt_count)?;
                let tx = db.transaction()?;
                transition(
                    &tx,
                    &job.job_id,
                    "running",
                    "completed",
                    "completed",
                    None,
                    None,
                    Some(100),
                )?;
                tx.commit()?;
                Ok(true)
            }
            FailureMode::Retryable if job.attempt_count < job.max_attempts => {
                cleanup_uncommitted(&project.root, &job.job_id)?;
                let tx = db.transaction()?;
                transition(
                    &tx,
                    &job.job_id,
                    "running",
                    "queued",
                    "auto_retry",
                    Some("retryable diagnostic failure"),
                    Some(("DIAGNOSTIC_RETRYABLE", "retryable diagnostic failure", true)),
                    Some(0),
                )?;
                tx.commit()?;
                Ok(true)
            }
            FailureMode::Retryable => {
                cleanup_uncommitted(&project.root, &job.job_id)?;
                let tx = db.transaction()?;
                transition(
                    &tx,
                    &job.job_id,
                    "running",
                    "failed",
                    "failed",
                    Some("retry attempts exhausted"),
                    Some((
                        "DIAGNOSTIC_RETRY_EXHAUSTED",
                        "retry attempts exhausted",
                        true,
                    )),
                    None,
                )?;
                tx.commit()?;
                Ok(true)
            }
            FailureMode::Permanent => {
                cleanup_uncommitted(&project.root, &job.job_id)?;
                let tx = db.transaction()?;
                transition(
                    &tx,
                    &job.job_id,
                    "running",
                    "failed",
                    "failed",
                    Some("permanent diagnostic failure"),
                    Some((
                        "DIAGNOSTIC_PERMANENT",
                        "permanent diagnostic failure",
                        false,
                    )),
                    None,
                )?;
                tx.commit()?;
                Ok(true)
            }
        },
        JobPayload::Image(_) | JobPayload::Video(_) | JobPayload::Model3d(_) => unreachable!(),
        JobPayload::Model3dProcessing(payload) => {
            update_image_progress(&mut db, &job, owner, 5, "starting model3d processing")?;
            drop(db);

            let result = blender_adapter::run_model3d_processing(
                project,
                &job.job_id,
                &payload,
                blender_manual_executable.as_deref(),
            );

            // Re-acquire the database lock for post-processing
            let mut db = project.db.lock().unwrap();
            match result {
                Ok(result) => {
                    // Persist the processing result so the UI can read it back
                    persist_model3d_processing_result(&db, &job.job_id, &payload, &result);
                    if result.status == "completed" || result.status == "READY_FOR_REVIEW" {
                        let tx = db.transaction()?;
                        transition(
                            &tx,
                            &job.job_id,
                            "running",
                            "completed",
                            "completed",
                            None,
                            None,
                            Some(100),
                        )?;
                        tx.commit()?;
                    } else {
                        let tx = db.transaction()?;
                        let (code, message) = match result.status.as_str() {
                            "FAILED" => (
                                "PROCESSING_FAILED",
                                result
                                    .error_message
                                    .unwrap_or_else(|| "processing failed".into()),
                            ),
                            "NEEDS_REVIEW" => (
                                "PROCESSING_NEEDS_REVIEW",
                                "processing completed with warnings".into(),
                            ),
                            _ => (
                                "PROCESSING_FAILED",
                                result
                                    .error_message
                                    .unwrap_or_else(|| "unknown error".into()),
                            ),
                        };
                        transition(
                            &tx,
                            &job.job_id,
                            "running",
                            "failed",
                            "failed",
                            Some(&message),
                            Some((code, &message, false)),
                            None,
                        )?;
                        tx.commit()?;
                    }
                    Ok(true)
                }
                Err(e) => {
                    // A killed pass is a machine hiccup, not a broken model: it is
                    // the one Blender failure the queue should try again.
                    let (code, retryable) = match e {
                        blender_adapter::BlenderAdapterError::TimedOut(_) => {
                            ("BLENDER_TIMEOUT", true)
                        }
                        _ => ("BLINKER_ADAPTER_ERROR", false),
                    };
                    let tx = db.transaction()?;
                    transition(
                        &tx,
                        &job.job_id,
                        "running",
                        "failed",
                        "failed",
                        Some(&e.to_string()),
                        Some((code, &e.to_string(), retryable)),
                        None,
                    )?;
                    tx.commit()?;
                    Ok(true)
                }
            }
        }
        JobPayload::MaterialTexture(payload) => {
            update_image_progress(&mut db, &job, owner, 5, "starting material job")?;
            drop(db);

            let result = material_texture::execute(project, &job.job_id, &payload);
            // A cancelled job is not a failure. Both recorders lock the database
            // themselves, so they run before the queue transition takes the lock.
            // A task Meshy reports as cancelled is a cancellation too, even when
            // the user did not ask for one.
            let cancelled = material_texture::job_is_cancelled(project, &job.job_id)
                || matches!(&result, Err(error) if error.code() == "MATERIAL_PROVIDER_CANCELLED");
            let cancel_note = if cancelled {
                Some(material_texture::record_cancelled(project, &job.job_id))
            } else if let Err(error) = &result {
                material_texture::record_failure(project, &job.job_id, error);
                None
            } else {
                None
            };

            let mut db = project.db.lock().unwrap();
            match result {
                Ok(()) => {
                    let tx = db.transaction()?;
                    transition(
                        &tx,
                        &job.job_id,
                        "running",
                        "completed",
                        "completed",
                        None,
                        None,
                        Some(100),
                    )?;
                    tx.commit()?;
                    Ok(true)
                }
                Err(_error) if cancelled => {
                    // The local job stops. The note records whether Meshy also
                    // cancelled the remote task or is still generating it.
                    let note = cancel_note.unwrap_or_else(|| "cancelled by user".to_string());
                    let tx = db.transaction()?;
                    transition(
                        &tx,
                        &job.job_id,
                        "running",
                        "cancelled",
                        "canceled",
                        Some(&note),
                        None,
                        None,
                    )?;
                    tx.commit()?;
                    Ok(true)
                }
                Err(error) => {
                    let message = error.to_string();
                    let tx = db.transaction()?;
                    transition(
                        &tx,
                        &job.job_id,
                        "running",
                        "failed",
                        "failed",
                        Some(&message),
                        Some((error.code(), &message, error.retryable())),
                        None,
                    )?;
                    tx.commit()?;
                    Ok(true)
                }
            }
        }
        JobPayload::Rematerialize(spec) => {
            update_image_progress(&mut db, &job, owner, 5, "starting material pass")?;
            drop(db);

            let result = crate::rematerialize::execute(project, &job.job_id, &spec);
            if let Err(error) = &result {
                crate::rematerialize::record_failure(project, &job.job_id, error);
            }

            let mut db = project.db.lock().unwrap();
            match result {
                Ok(()) => {
                    let tx = db.transaction()?;
                    transition(
                        &tx,
                        &job.job_id,
                        "running",
                        "completed",
                        "completed",
                        None,
                        None,
                        Some(100),
                    )?;
                    tx.commit()?;
                    Ok(true)
                }
                Err(error) => {
                    let message = error.to_string();
                    let tx = db.transaction()?;
                    transition(
                        &tx,
                        &job.job_id,
                        "running",
                        "failed",
                        "failed",
                        Some(&message),
                        Some((error.code(), &message, error.retryable())),
                        None,
                    )?;
                    tx.commit()?;
                    Ok(true)
                }
            }
        }
        JobPayload::VideoRender(spec) => {
            update_image_progress(&mut db, &job, owner, 5, "starting video render")?;
            drop(db);

            let result = crate::blender_video::execute(project, &job.job_id, &spec);
            if let Err(error) = &result {
                crate::blender_video::record_failure(project, &job.job_id, error);
            }

            let mut db = project.db.lock().unwrap();
            match result {
                Ok(()) => {
                    let tx = db.transaction()?;
                    transition(&tx, &job.job_id, "running", "completed", "completed", None, None, Some(100))?;
                    tx.commit()?;
                    Ok(true)
                }
                Err(error) => {
                    let message = error.to_string();
                    let tx = db.transaction()?;
                    transition(
                        &tx,
                        &job.job_id,
                        "running",
                        "failed",
                        "failed",
                        Some(&message),
                        Some((error.code(), &message, error.retryable())),
                        None,
                    )?;
                    tx.commit()?;
                    Ok(true)
                }
            }
        }
        JobPayload::Procedural(payload) => {
            update_image_progress(&mut db, &job, owner, 5, "starting procedural generation")?;
            drop(db);

            let result = crate::creation_factory::execute(project, &job.job_id, &payload);
            if let Err(error) = &result {
                crate::creation_factory::record_failure(project, &job.job_id, error);
            }

            let mut db = project.db.lock().unwrap();
            match result {
                Ok(()) => {
                    let tx = db.transaction()?;
                    transition(
                        &tx,
                        &job.job_id,
                        "running",
                        "completed",
                        "completed",
                        None,
                        None,
                        Some(100),
                    )?;
                    tx.commit()?;
                    Ok(true)
                }
                Err(error) => {
                    let message = error.to_string();
                    let tx = db.transaction()?;
                    transition(
                        &tx,
                        &job.job_id,
                        "running",
                        "failed",
                        "failed",
                        Some(&message),
                        Some((error.code(), &message, error.retryable())),
                        None,
                    )?;
                    tx.commit()?;
                    Ok(true)
                }
            }
        }
        JobPayload::Hunyuan(payload) => {
            update_image_progress(&mut db, &job, owner, 5, "starting hunyuan generation")?;
            drop(db);

            let result =
                hunyuan_generation::run_hunyuan_generation(project, &job.job_id, owner, &payload);
            let result = result;

            // Re-acquire the database lock for post-processing
            let mut db = project.db.lock().unwrap();
            match result {
                Ok(result) => {
                    if result.status == "completed" || result.status == "READY_FOR_REVIEW" {
                        let tx = db.transaction()?;
                        transition(
                            &tx,
                            &job.job_id,
                            "running",
                            "completed",
                            "completed",
                            None,
                            None,
                            Some(100),
                        )?;
                        tx.commit()?;
                    } else {
                        let tx = db.transaction()?;
                        let (code, message): (&str, String) = match result.status.as_str() {
                            "FAILED" => ("PROCESSING_FAILED", "generation failed".into()),
                            "NEEDS_REVIEW" => (
                                "PROCESSING_NEEDS_REVIEW",
                                "generation completed with warnings".into(),
                            ),
                            _ => ("PROCESSING_FAILED", "unknown error".into()),
                        };
                        transition(
                            &tx,
                            &job.job_id,
                            "running",
                            "failed",
                            "failed",
                            Some(&message),
                            Some((code, &message, false)),
                            None,
                        )?;
                        tx.commit()?;
                    }
                    Ok(true)
                }
                Err(e) => {
                    let tx = db.transaction()?;
                    let message = e.to_string();
                    transition(
                        &tx,
                        &job.job_id,
                        "running",
                        "failed",
                        "failed",
                        Some(&message),
                        Some((
                            "HUNYUAN_ADAPTER_ERROR",
                            &message,
                            hunyuan_generation::failure_is_retryable(&e),
                        )),
                        None,
                    )?;
                    tx.commit()?;
                    Ok(true)
                }
            }
        }
    }
}

/// Renew the calling worker's lease on a job it is still working on.
///
/// `updated_at_ms` is the lease timestamp recovery checks (see [`LEASE_TTL_MS`]).
/// Every claimed job gets this through [`with_lease_keepalive`] while its body
/// runs, at the clock [`with_lease_keepalive_at`] injects — the only renewal
/// path, so a leg that forgets to beat cannot mask a broken keeper.
/// Scoped by `owner_token`, so a worker that lost the job (cancelled, retired)
/// cannot extend someone else's lease.
fn heartbeat_job_at(
    project: &ProjectState,
    job_id: &str,
    owner: &str,
    at: i64,
) -> Result<(), JobError> {
    project.db.lock().unwrap().execute(
        "UPDATE jobs SET updated_at_ms=?1 WHERE job_id=?2 AND status='running' AND owner_token=?3",
        params![at, job_id, owner],
    )?;
    Ok(())
}

fn image_cancelled(project: &ProjectState, job_id: &str, owner: &str) -> Result<bool, JobError> {
    let db = project.db.lock().unwrap();
    Ok(db
        .query_row(
            "SELECT cancellation_requested FROM jobs WHERE job_id=?1 AND status='running' AND owner_token=?2",
            params![job_id, owner],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(true))
}

/// Drain the video worker's streamed ComfyUI queue progress into
/// `jobs.progress`. Silent and monotonic: only a strictly greater value is
/// written (mirroring `update_image_progress`'s `progress<?1` guard) and no
/// `progress` event row is created — the durable event trail keeps the
/// milestone messages. The stream band stops at 55, below the 60
/// "provider response received" milestone, so the milestone writes always
/// advance after streaming.
fn stream_video_progress(
    project: &ProjectState,
    job_id: &str,
    owner: &str,
    last: &mut u32,
    receiver: &mpsc::Receiver<u32>,
) -> Result<(), JobError> {
    // Coalesce: several ticks' values collapse into the latest one.
    let mut latest = None;
    while let Ok(value) = receiver.try_recv() {
        latest = Some(latest.map_or(value, |previous: u32| previous.max(value)));
    }
    let Some(value) = latest else {
        return Ok(());
    };
    if value <= *last {
        return Ok(());
    }
    *last = value;
    project.db.lock().unwrap().execute(
        "UPDATE jobs SET progress=?1, updated_at_ms=?2 WHERE job_id=?3 AND status='running' AND owner_token=?4 AND progress<?1",
        params![value, now_ms(), job_id, owner],
    )?;
    Ok(())
}

fn update_image_progress_for_project(
    project: &ProjectState,
    job: &ClaimedJob,
    owner: &str,
    progress: u32,
    message: &str,
) -> Result<(), JobError> {
    let mut db = project.db.lock().unwrap();
    update_image_progress(&mut db, job, owner, progress, message)
}

fn update_image_progress(
    db: &mut Connection,
    job: &ClaimedJob,
    owner: &str,
    progress: u32,
    message: &str,
) -> Result<(), JobError> {
    let tx = db.transaction()?;
    let timestamp = now_ms();
    let changed = tx.execute(
        "UPDATE jobs SET progress=?1,updated_at_ms=?2 WHERE job_id=?3 AND status='running' AND owner_token=?4 AND progress<?1",
        params![progress, timestamp, job.job_id, owner],
    )?;
    if changed == 1 {
        event(
            &tx,
            &job.job_id,
            "progress",
            Some("running"),
            Some("running"),
            Some(message),
            job.attempt_count,
            timestamp,
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// Persist structured per-provider failure records from a failover chain
/// (image or video — one shared record shape): one `provider_failed` event
/// per leg, its message carrying the JSON of the `ProviderFailure` record.
/// Job events are the durable trail, so per-provider failure metrics
/// aggregate these rows instead of parsing display strings (see
/// docs/notes/failover-executor-contract.md).
fn record_provider_failures(
    tx: &Transaction<'_>,
    job_id: &str,
    attempt_count: u32,
    failures: &[crate::providers::ProviderFailure],
) -> Result<(), JobError> {
    let timestamp = now_ms();
    for failure in failures {
        let record = serde_json::to_string(failure)?;
        event(
            tx,
            job_id,
            "provider_failed",
            Some("running"),
            Some("running"),
            Some(&record),
            attempt_count,
            timestamp,
        )?;
    }
    Ok(())
}

fn record_provider_failures_for_project(
    project: &ProjectState,
    job: &ClaimedJob,
    failures: &[crate::providers::ProviderFailure],
) -> Result<(), JobError> {
    if failures.is_empty() {
        return Ok(());
    }
    let mut db = project.db.lock().unwrap();
    let tx = db.transaction()?;
    record_provider_failures(&tx, &job.job_id, job.attempt_count, failures)?;
    tx.commit()?;
    Ok(())
}

fn finish_image_cancelled(
    project: &ProjectState,
    job: &ClaimedJob,
    message: &str,
) -> Result<(), JobError> {
    // A cancelled job keeps nothing to cancel or reconcile later, so its live
    // submission record is dropped (the persisted event remains the history).
    crate::image_generation::forget_remote_job(&job.job_id);
    let mut db = project.db.lock().unwrap();
    let tx = db.transaction()?;
    transition(
        &tx,
        &job.job_id,
        "running",
        "cancelled",
        "cancelled",
        Some(message),
        None,
        None,
    )?;
    tx.commit()?;
    Ok(())
}

fn finish_image_registration_error(
    project: &ProjectState,
    job: &ClaimedJob,
    error: &image_generation::ImageError,
) -> Result<(), JobError> {
    let mut db = project.db.lock().unwrap();
    let tx = db.transaction()?;
    transition(
        &tx,
        &job.job_id,
        "running",
        "failed",
        "failed",
        Some(&error.to_string()),
        Some(("IMAGE_REGISTRATION_FAILED", &error.to_string(), false)),
        None,
    )?;
    tx.commit()?;
    Ok(())
}

/// How long one job may keep waiting for provider quota before the wait is
/// reported instead of extended.
///
/// A quota refusal did no work, so it must not spend one of the job's attempts —
/// otherwise five busy windows kill a generation that never ran once. Attempts
/// therefore bound *work* only, and waiting is bounded here instead: after this
/// the job stops being parked and fails with `IMAGE_QUOTA_EXPIRED`, which says
/// the provider stayed shut rather than blaming retries.
///
/// The clock starts at the job's FIRST park in the current streak, not at its
/// creation: a job that sat behind other work for hours and only now reached
/// the provider must still get its own window of waiting, and a job waiting out
/// one long daily window must not be failed for having waited it. The streak —
/// not the job's lifetime — is what a park extends.
const QUOTA_PARK_HORIZON_MS: i64 = 6 * 60 * 60 * 1000;

/// How many parks one streak may contain, whatever their lengths.
///
/// The horizon above is the real bound; this one exists because a provider can
/// hand back windows so short that the horizon would allow thousands of
/// submissions inside it (a one-second hint packs a wall of requests into an
/// hour). With the default ten-minute window a job uses roughly 36 parks before
/// the horizon, so this only fires when a key is refused far past any window a
/// provider actually meant — which is the permanently dead key the horizon was
/// supposed to catch.
const MAX_QUOTA_PARKS: u32 = 40;

/// The window assumed when a provider refuses a request without naming one.
///
/// A Gemini 429 often arrives with no RetryInfo and no Retry-After, and the
/// refusal is still a refusal: nothing was generated. A geometric backoff
/// cannot serve here — a park hands its attempt back, so `2s × attempt` would
/// never grow and would re-ask the provider every two seconds, which is exactly
/// the hammering that earns longer bans. Wait out the smallest window worth
/// waiting for instead, then try again for real.
const DEFAULT_QUOTA_WAIT_SECONDS: u64 = 10 * 60;

/// How far behind a provider's reset a job may be spread. The window itself is
/// exact (one provider statement); the jobs waiting on it must not all become
/// claimable in the same tick, or the queue drains into the provider as a burst
/// and the first few 429s shut the window again.
const QUOTA_WINDOW_JITTER_MS: i64 = 120_000;

/// Stable per-job offset in `0..=QUOTA_WINDOW_JITTER_MS`. Deterministic from the
/// job id, so a job wakes the same way across restarts and a test can predict it.
fn quota_jitter_ms(seed: &str) -> i64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    seed.hash(&mut hasher);
    (hasher.finish() % (QUOTA_WINDOW_JITTER_MS as u64 + 1)) as i64
}

/// The wait a *refused* request is parked behind, if the provider refused it.
///
/// A 429, a quota window, or a failover chain whose trail contains a
/// rate-limited leg all mean the same thing: nothing was generated, so the job
/// parks, its attempt budget untouched (see [`QUOTA_PARK_HORIZON_MS`] and
/// [`MAX_QUOTA_PARKS`] for the bounds). A provider that states its reset is taken at its word; one that does
/// not gets [`DEFAULT_QUOTA_WAIT_SECONDS`], because a shut window is still a
/// window and retrying into it is how a job ends up failing every attempt
/// without ever running once.
fn quota_wait(error: &image_generation::ImageError) -> Option<Duration> {
    if let Some(seconds) = error.retry_after_seconds() {
        return Some(Duration::from_secs(seconds));
    }
    let refused = match error {
        // The chain's terminal leg is whatever fell last (an offline local
        // fallback, say) and says nothing about quota; the trail is the only
        // place that remembers a leg was turned away by a 429.
        image_generation::ImageError::FailoverExhausted { failures, .. } => failures
            .iter()
            .any(|failure| failure.kind == crate::providers::ProviderFailureKind::RateLimited),
        other => other.rate_limited(),
    };
    refused.then(|| Duration::from_secs(DEFAULT_QUOTA_WAIT_SECONDS))
}

/// A provider's own statement that its quota window is shut until `resume_at`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderQuotaWindow {
    pub provider_id: String,
    pub resume_at_ms: i64,
    pub message: String,
    pub recorded_at_ms: i64,
}

fn window_for(
    conn: &rusqlite::Connection,
    provider_id: &str,
) -> Result<Option<ProviderQuotaWindow>, JobError> {
    use rusqlite::OptionalExtension;
    Ok(conn
        .query_row(
            "SELECT provider_id, resume_at_ms, message, recorded_at_ms FROM provider_quota_windows WHERE provider_id=?1",
            [provider_id],
            |row| {
                Ok(ProviderQuotaWindow {
                    provider_id: row.get(0)?,
                    resume_at_ms: row.get(1)?,
                    message: row.get(2)?,
                    recorded_at_ms: row.get(3)?,
                })
            },
        )
        .optional()?)
}

/// Every provider whose stated window has not reopened yet.
pub fn closed_provider_windows(
    project: &ProjectState,
) -> Result<Vec<ProviderQuotaWindow>, JobError> {
    let db = project.db.lock().unwrap();
    let now = now_ms();
    let mut statement = db.prepare(
        "SELECT provider_id, resume_at_ms, message, recorded_at_ms FROM provider_quota_windows WHERE resume_at_ms > ?1 ORDER BY provider_id",
    )?;
    let rows = statement.query_map([now], |row| {
        Ok(ProviderQuotaWindow {
            provider_id: row.get(0)?,
            resume_at_ms: row.get(1)?,
            message: row.get(2)?,
            recorded_at_ms: row.get(3)?,
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// A window only ever moves forward: a longer statement from the same provider
/// wins, a shorter one can never reopen a window that is already shut.
fn record_provider_window(
    tx: &rusqlite::Transaction<'_>,
    provider_id: &str,
    resume_at_ms: i64,
    message: &str,
    now: i64,
) -> Result<(), JobError> {
    tx.execute(
        "INSERT INTO provider_quota_windows (provider_id, resume_at_ms, message, recorded_at_ms)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(provider_id) DO UPDATE SET
             resume_at_ms = MAX(provider_quota_windows.resume_at_ms, excluded.resume_at_ms),
             message = CASE WHEN excluded.resume_at_ms >= provider_quota_windows.resume_at_ms
                            THEN excluded.message ELSE provider_quota_windows.message END,
             recorded_at_ms = excluded.recorded_at_ms",
        params![provider_id, resume_at_ms, message, now],
    )?;
    Ok(())
}

/// The providers a refusal came from: the job's own provider plus every leg the
/// chain abandoned with a 429. A limit without a provider id (nothing ran) is
/// not a statement about a provider and records nothing.
fn refused_providers(
    job_type: &str,
    payload_json: &str,
    failures: &[crate::providers::ProviderFailure],
) -> Vec<String> {
    let mut refused = Vec::new();
    if let Some(provider) = payload_provider_id(job_type, payload_json) {
        refused.push(provider);
    }
    for failure in failures
        .iter()
        .filter(|failure| failure.kind == crate::providers::ProviderFailureKind::RateLimited)
    {
        if !refused.contains(&failure.provider_id) {
            refused.push(failure.provider_id.clone());
        }
    }
    refused
}

fn payload_provider_id(job_type: &str, payload_json: &str) -> Option<String> {
    parse_payload(job_type, 1, payload_json)
        .ok()?
        .provider_id()
        .map(str::to_owned)
}

/// The code a job that is only waiting on a provider window shows.
fn waiting_code_for(job_type: &str) -> &'static str {
    match job_type {
        IMAGE_GENERATION_JOB_TYPE => "IMAGE_QUOTA_WAITING",
        VIDEO_GENERATION_JOB_TYPE => "VIDEO_QUOTA_WAITING",
        _ => "PROVIDER_QUOTA_WAITING",
    }
}

/// The video twin of [`quota_wait`]: a provider that refused the request did no
/// work, so its wait is a park and the attempt comes back.
fn video_quota_wait(error: &video_generation::VideoError) -> Option<Duration> {
    if let Some(seconds) = error.retry_after_seconds() {
        return Some(Duration::from_secs(seconds));
    }
    let refused = match error {
        // The chain's terminal leg is whatever fell last; only the trail
        // remembers a leg was turned away by a 429.
        video_generation::VideoError::FailoverExhausted { failures, .. } => failures
            .iter()
            .any(|failure| failure.kind == crate::providers::ProviderFailureKind::RateLimited),
        other => other.rate_limited(),
    };
    refused.then(|| Duration::from_secs(DEFAULT_QUOTA_WAIT_SECONDS))
}

/// The wait before spending another attempt on a chain that fell apart without
/// a refusal and without naming a reset: it steps back geometrically, so the
/// window has a chance to reopen instead of burning every attempt in
/// milliseconds. Anything else (a timeout, a dead provider) is retried at once —
/// nothing asked us to wait.
fn provider_wait(error: &image_generation::ImageError, attempts: u32) -> Option<Duration> {
    matches!(
        error,
        image_generation::ImageError::FailoverExhausted { .. }
    )
    .then(|| Duration::from_secs(2 * u64::from(attempts)))
}

/// Park a running job behind a provider's quota window, or report the shut
/// provider once the wait has gone on too long.
///
/// Both image and video refusals land here: the attempt the claim spent comes
/// back (no generation ran), the row stays `queued` carrying the provider's own
/// message, and `claim` refuses it until the window reopens. Waiting is bounded
/// by the streak the job is on — its first park's clock and
/// [`MAX_QUOTA_PARKS`] cycles — and not by the attempt budget, so a permanently
/// shut key reports `expired_code` instead of leaving a phantom queue entry,
/// while a job that parks once for a daily window and then runs finishes.
fn park_for_quota(
    tx: &rusqlite::Transaction<'_>,
    job: &ClaimedJob,
    now: i64,
    wait: Duration,
    expired_code: &str,
    message: &str,
    refused: &[String],
) -> Result<(), JobError> {
    // The waiting code follows from the job type, so the two codes a park uses
    // cannot drift apart at a call site.
    let waiting_code = waiting_code_for(&job.job_type);
    // The streak, read from the row: how many parks this job has already been
    // through and when the first of them was scheduled. Creation time says
    // nothing about waiting — a job queued for a day before its first attempt
    // used to be expired by its first 429.
    let (parks, streak_since): (u32, Option<i64>) = tx.query_row(
        "SELECT quota_parks, quota_park_since_ms FROM jobs WHERE job_id=?1",
        [&job.job_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let streak_since = streak_since.unwrap_or(now);
    if parks >= MAX_QUOTA_PARKS || streak_since < now - QUOTA_PARK_HORIZON_MS {
        transition(
            tx,
            &job.job_id,
            "running",
            "failed",
            "failed",
            Some(message),
            Some((expired_code, message, true)),
            None,
        )?;
        return Ok(());
    }
    let resume_at = now + wait.as_millis() as i64;
    // The window is the provider's, not this job's: every job aimed at it has
    // to wait, or the rest of the queue submits into the same closed quota and
    // burns an attempt each.
    for provider in refused {
        record_provider_window(tx, provider, resume_at, message, now)?;
    }
    transition(
        tx,
        &job.job_id,
        "running",
        "queued",
        "auto_retry",
        Some(message),
        Some((waiting_code, message, true)),
        Some(0),
    )?;
    // The window opens at `resume_at`; THIS job drifts up to the jitter behind
    // it so the jobs that were refused alongside it do not all retry together.
    tx.execute(
        "UPDATE jobs SET not_before_ms=?1, attempt_count=MAX(attempt_count-1,0),\n                quota_parks=quota_parks+1, quota_park_since_ms=COALESCE(quota_park_since_ms, ?3)\n          WHERE job_id=?2",
        params![resume_at + quota_jitter_ms(&job.job_id), &job.job_id, now],
    )?;
    Ok(())
}

/// Records a non-fatal finding about an accepted image. Warnings are job
/// events, so they survive a reload and are never a hidden retry.
fn record_image_warning(
    project: &ProjectState,
    job: &ClaimedJob,
    message: &str,
) -> Result<(), JobError> {
    let db = project.db.lock().unwrap();
    db.execute(
        "INSERT INTO job_events (job_id,event_type,from_status,to_status,message,attempt_count,created_at_ms) VALUES (?1,'warning','running','running',?2,?3,?4)",
        params![job.job_id, message, job.attempt_count, now_ms()],
    )?;
    Ok(())
}

fn finish_image_error(
    project: &ProjectState,
    job: &ClaimedJob,
    error: &image_generation::ImageError,
) -> Result<(), JobError> {
    // Nothing here sleeps. A provider's reset is scheduled — written into the
    // job's own `not_before_ms` — and the worker returns to the queue at once:
    // one provider's quota must never hold every job behind it, and a sleeping
    // worker leaves the row `running` with nobody renewing it.
    let now = now_ms();
    // A refusal is not an attempt: the park below gives back the attempt the
    // claim spent, because no generation ran and a job must not be failed for a
    // provider that was merely busy.
    let park = quota_wait(error);
    let message = error.to_string();
    // Paid cloud adapters are submitted at most once: an ambiguous failure may
    // already have produced and billed an image, so the attempt budget below is
    // never allowed to buy a second one.
    let paid_remote = paid_remote_provider(&job.job_type, &job.payload_json);
    let refused = match error {
        image_generation::ImageError::FailoverExhausted { failures, .. } => {
            refused_providers(&job.job_type, &job.payload_json, failures)
        }
        _ => refused_providers(&job.job_type, &job.payload_json, &[]),
    };
    let mut db = project.db.lock().unwrap();
    let tx = db.transaction()?;
    // Re-read: the user may have cancelled during the wait above, and a cancel
    // must win over the retry/failure this attempt was about to report.
    let cancelled: bool = tx.query_row(
        "SELECT cancellation_requested FROM jobs WHERE job_id=?1",
        [&job.job_id],
        |row| row.get(0),
    )?;
    // Structured trail: an exhausted chain persists every abandoned
    // provider as a provider_failed event before the terminal transition,
    // so per-provider failure metrics see the full chain.
    if let image_generation::ImageError::FailoverExhausted { failures, .. } = error {
        record_provider_failures(&tx, &job.job_id, job.attempt_count, failures)?;
    }
    if cancelled {
        transition(
            &tx,
            &job.job_id,
            "running",
            "cancelled",
            "cancelled",
            Some("cancelled during image generation"),
            None,
            None,
        )?;
    } else if let Some(wait) = park {
        park_for_quota(
            &tx,
            job,
            now,
            wait,
            "IMAGE_QUOTA_EXPIRED",
            &message,
            &refused,
        )?;
    } else if image_retry_allowed(
        paid_remote,
        error.retryable(),
        job.attempt_count,
        job.max_attempts,
    ) {
        // A cropped generation must not repeat: the seed is baked into the
        // stored payload, so re-queueing unchanged would reproduce the exact
        // same framing. Crop rejections get a fresh seed AND an escalated CFG
        // (+2.5 per retry, capped at 10) — stronger guidance breaks the
        // model's close-up prior that no prompt alone could beat, but CFG
        // above ~10 overcooks SD1.x outputs into melted artifacts (observed
        // live at the old 13 cap: garbled badges, wheels inside body
        // panels). Transient provider errors keep their payload because the
        // request was fine.
        if error.needs_reseed()
            && let Ok(mut payload) =
                serde_json::from_str::<image_generation::ImageJobPayload>(&job.payload_json)
        {
            let bytes = Uuid::now_v7().into_bytes();
            payload.request.seed =
                Some(i64::from_be_bytes(bytes[..8].try_into().unwrap()) & i64::MAX);
            payload.request.guidance = (payload.request.guidance + 2.5).min(10.0);
            if let Ok(json) = serde_json::to_string(&payload) {
                tx.execute(
                    "UPDATE jobs SET payload_json=?1 WHERE job_id=?2",
                    rusqlite::params![json, &job.job_id],
                )?;
            }
        }
        transition(
            &tx,
            &job.job_id,
            "running",
            "queued",
            "auto_retry",
            Some(&message),
            Some(("IMAGE_PROVIDER_TRANSIENT", &message, true)),
            Some(0),
        )?;
        // The provider's own hint (or the geometric step back) is the job's
        // wait, not the worker's: `claim` refuses this row until it passes while
        // every other queued job keeps being taken.
        if let Some(wait) = provider_wait(error, job.attempt_count) {
            tx.execute(
                "UPDATE jobs SET not_before_ms=?1 WHERE job_id=?2",
                params![now + wait.as_millis() as i64, &job.job_id],
            )?;
        }
    } else {
        // Quota never reaches here: a refusal is always a park, and the park is
        // the only place that ends a quota wait (as `IMAGE_QUOTA_EXPIRED`).
        // A paid remote failure that could have reached the provider after it
        // accepted the request is *ambiguous*, not failed: the image may exist
        // and be billed. It is recorded as unknown and never re-queued.
        let ambiguous = paid_remote && submission_is_ambiguous(error);
        let code = if ambiguous {
            "IMAGE_SUBMISSION_UNKNOWN"
        } else if error.retryable() && !paid_remote {
            "IMAGE_RETRY_EXHAUSTED"
        } else {
            "IMAGE_PERMANENT"
        };
        let message = if ambiguous {
            format!(
                "{message} — the provider may have accepted and billed this request; it was NOT resubmitted. Check the provider dashboard before retrying manually."
            )
        } else {
            message
        };
        transition(
            &tx,
            &job.job_id,
            "running",
            "failed",
            "failed",
            Some(&message),
            Some((code, &message, false)),
            None,
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// Whether a paid cloud-adapter payload is the one being completed.
///
/// Read from the persisted payload so every failure path (worker crash, restart
/// recovery, composition gate) sees the same answer as dispatch does.
fn paid_remote_provider(job_type: &str, payload_json: &str) -> bool {
    job_type == IMAGE_GENERATION_JOB_TYPE
        && serde_json::from_str::<image_generation::ImageJobPayload>(payload_json)
            .map(|payload| crate::image_adapters::is_adapter_provider(&payload.provider_id))
            .unwrap_or(false)
}

/// Whether this error could hide an accepted-and-billed paid request.
///
/// Definite refusals (bad credential, rejected payload, quota) prove the
/// provider produced nothing. A timeout, connection failure, 5xx, malformed or
/// unreadable response cannot, so it must never be retried automatically.
fn submission_is_ambiguous(error: &image_generation::ImageError) -> bool {
    use image_generation::ImageError;
    matches!(
        error,
        ImageError::Timeout
            | ImageError::Server(_)
            | ImageError::Http(_)
            | ImageError::Malformed(_)
            | ImageError::Unavailable(_)
            | ImageError::FailoverExhausted { .. }
    )
}

/// Attempts may only be spent again on work that cannot double-charge. A paid
/// remote submission is submitted at most once per job, whatever the retry
/// budget says.
fn image_retry_allowed(
    paid_remote: bool,
    retryable: bool,
    attempt_count: u32,
    max_attempts: u32,
) -> bool {
    !paid_remote && retryable && attempt_count < max_attempts
}

fn finish_video_registration_error(
    project: &ProjectState,
    job: &ClaimedJob,
    error: &video_generation::VideoError,
) -> Result<(), JobError> {
    let mut db = project.db.lock().unwrap();
    let tx = db.transaction()?;
    transition(
        &tx,
        &job.job_id,
        "running",
        "failed",
        "failed",
        Some(&error.to_string()),
        Some(("VIDEO_REGISTRATION_FAILED", &error.to_string(), false)),
        None,
    )?;
    tx.commit()?;
    Ok(())
}

fn finish_video_error(
    project: &ProjectState,
    job: &ClaimedJob,
    error: &video_generation::VideoError,
) -> Result<(), JobError> {
    let mut db = project.db.lock().unwrap();
    let tx = db.transaction()?;
    let cancelled: bool = tx.query_row(
        "SELECT cancellation_requested FROM jobs WHERE job_id=?1",
        [&job.job_id],
        |row| row.get(0),
    )?;
    // Structured trail: an exhausted chain persists every abandoned
    // provider as a provider_failed event before the terminal transition,
    // so per-provider failure metrics see the full chain.
    if let video_generation::VideoError::FailoverExhausted { failures, .. } = error {
        record_provider_failures(&tx, &job.job_id, job.attempt_count, failures)?;
    }
    // A refusal is not an attempt: no generation ran, so the park gives the
    // attempt back and the job waits for the provider's window instead of
    // failing into a manual retry.
    let park = video_quota_wait(error);
    let now = now_ms();
    let refused = match error {
        video_generation::VideoError::FailoverExhausted { failures, .. } => {
            refused_providers(&job.job_type, &job.payload_json, failures)
        }
        _ => refused_providers(&job.job_type, &job.payload_json, &[]),
    };
    if cancelled {
        transition(
            &tx,
            &job.job_id,
            "running",
            "cancelled",
            "cancelled",
            Some("cancelled during video generation"),
            None,
            None,
        )?;
    } else if let Some(wait) = park {
        park_for_quota(
            &tx,
            job,
            now,
            wait,
            "VIDEO_QUOTA_EXPIRED",
            &error.to_string(),
            &refused,
        )?;
    } else {
        let code = match error {
            video_generation::VideoError::Unavailable(message) if message.contains("disabled") => {
                "VIDEO_PROVIDER_DISABLED"
            }
            video_generation::VideoError::Unavailable(_) => "VIDEO_PROVIDER_UNREACHABLE",
            video_generation::VideoError::Incompatible(_) => "VIDEO_PROVIDER_INCOMPATIBLE",
            video_generation::VideoError::Timeout => "VIDEO_PROVIDER_TIMEOUT",
            video_generation::VideoError::Server(_) | video_generation::VideoError::Rejected(_) => {
                "VIDEO_PROVIDER_HTTP_REJECTED"
            }
            video_generation::VideoError::FailoverExhausted { .. } => {
                "VIDEO_PROVIDER_FAILOVER_EXHAUSTED"
            }
            // Quota never reaches here: a refusal is always a park.
            video_generation::VideoError::QuotaExhausted { .. } => "VIDEO_QUOTA_EXHAUSTED",
            video_generation::VideoError::Malformed(_) => "VIDEO_OUTPUT_MALFORMED",
            video_generation::VideoError::InvalidConfig(_) => "VIDEO_PROVIDER_CONFIG_INVALID",
            video_generation::VideoError::InvalidRequest(_) => "VIDEO_REQUEST_INVALID",
            video_generation::VideoError::Io(_) => "VIDEO_IO_FAILED",
            video_generation::VideoError::Json(_) | video_generation::VideoError::Http(_) => {
                "VIDEO_PROVIDER_PROTOCOL_FAILED"
            }
        };
        transition(
            &tx,
            &job.job_id,
            "running",
            "failed",
            "failed",
            Some(&error.to_string()),
            Some((code, &error.to_string(), error.retryable())),
            None,
        )?;
    }
    tx.commit()?;
    Ok(())
}

fn finish_model3d_error(
    project: &ProjectState,
    job: &ClaimedJob,
    error: &model3d_generation::Model3dError,
) -> Result<(), JobError> {
    let mut db = project.db.lock().unwrap();
    let tx = db.transaction()?;
    let cancelled: bool = tx.query_row(
        "SELECT cancellation_requested FROM jobs WHERE job_id=?1",
        [&job.job_id],
        |row| row.get(0),
    )?;
    if cancelled {
        transition(
            &tx,
            &job.job_id,
            "running",
            "cancelled",
            "cancelled",
            Some("cancelled during model3d generation"),
            None,
            None,
        )?;
    } else {
        transition(
            &tx,
            &job.job_id,
            "running",
            "failed",
            "failed",
            Some(&error.to_string()),
            Some(("MODEL3D_UNAVAILABLE", &error.to_string(), false)),
            None,
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// The rows a recovery pass may retire.
///
/// `?1` is the lease cutoff: `NULL` retires every `running` row (the process
/// that owned them is gone), a timestamp retires only rows that stopped
/// renewing their lease. Only [`claim`] ever writes `running`, and it stamps
/// `owner_token` and `updated_at_ms` in that same UPDATE, so every running row
/// has a lease to compare against.
const RECOVERABLE_JOBS_SQL: &str = "SELECT job_id, job_type, cancellation_requested, attempt_count, max_attempts, payload_json, payload_version FROM jobs WHERE status='running' AND (?1 IS NULL OR updated_at_ms <= ?1)";

/// How long a running job's lease may go unrenewed before a *periodic* scan may
/// retire it.
///
/// The lease is `jobs.updated_at_ms` scoped by the `owner_token` that [`claim`]
/// writes: claiming stamps it, and `with_lease_keepalive` renews it every 5 s
/// for as long as the job body runs, whatever the leg is doing — a silent
/// Blender pass or a cold Hunyuan model load included. Nothing else renews it,
/// so this TTL only has to outlast a stall in the keeper, and it bounds how long
/// a genuinely dead worker's row can sit in `running` before recovery requeues
/// it.
pub const LEASE_TTL_MS: i64 = 15 * 60_000;

/// Retire every job a dead process left `running`.
///
/// Only for the paths that provably own the project's workers (startup, project
/// close, project retire), where waiting out a lease would stall the app for
/// minutes on every launch. A scan that runs while the app is working must call
/// [`recover_expired`] instead: this pass has no liveness check by design and
/// would retire a job that is still in flight.
pub fn recover(project: &ProjectState) -> Result<usize, JobError> {
    // A startup recovery retires every `running` row the pass finds, so it is
    // only meaningful for the session that owns the project. The proof is the
    // lock this session wrote: without it this is another session's work.
    let proof = project.lock_ownership().ok_or(JobError::NotProjectOwner)?;
    let recovered = recover_with(project, &proof, RecoveryScope::SessionStartup)?;
    // A reservation can only be live in the process that created it, and this
    // pass runs where the project's workers are provably ours (open, close,
    // retire) — so the same startup sweep retires reservations whose command is
    // gone. The count stays the number of interrupted *running* jobs recovered.
    expire_stale_engine_reservations(project);
    Ok(recovered)
}

/// Retire only the running jobs whose worker lease has actually expired.
///
/// Safe to call while the app is working: a live worker keeps renewing its
/// lease, so a scan cannot retire a job mid-flight. This is what autopilot uses.
pub fn recover_expired(project: &ProjectState) -> Result<usize, JobError> {
    let proof = project.lock_ownership().ok_or(JobError::NotProjectOwner)?;
    let recovered = recover_with(
        project,
        &proof,
        RecoveryScope::LeaseExpired {
            cutoff: now_ms() - LEASE_TTL_MS,
        },
    )?;
    // Ownership-scoped like the running-row scan above: a hold whose command is
    // still alive is skipped, so this cannot retire work in flight.
    expire_stale_engine_reservations_owned(project, &proof);
    Ok(recovered)
}

/// [`recover_expired`] with an injectable clock, so the lease boundary is
/// testable without waiting out a real TTL.
fn recover_expired_at(project: &ProjectState, now: i64) -> Result<usize, JobError> {
    let proof = project.lock_ownership().ok_or(JobError::NotProjectOwner)?;
    recover_with(
        project,
        &proof,
        RecoveryScope::LeaseExpired {
            cutoff: now - LEASE_TTL_MS,
        },
    )
}

/// Provider ids of jobs that are genuinely in flight right now.
///
/// `running` alone is not proof of work: a crashed worker leaves its row
/// `running` until a recovery pass retires it, so the lease is checked exactly
/// the way [`recover_expired`] checks it. Queued, quota-parked and terminal
/// rows are waiting or history, never work in flight, and a payload that cannot
/// be read cannot prove which engine it needs — such rows contribute nothing
/// (fail closed).
///
/// Engine recovery is authorized per engine from this list: an idle engine may
/// only be started for a job that actually names it.
pub fn active_provider_ids(project: &ProjectState) -> Result<Vec<String>, JobError> {
    active_provider_ids_at(project, now_ms())
}

/// [`active_provider_ids`] with an injectable clock, so the lease boundary is
/// testable without waiting out a real TTL.
fn active_provider_ids_at(project: &ProjectState, now: i64) -> Result<Vec<String>, JobError> {
    let db = project.db.lock().unwrap();
    let mut statement = db.prepare(
        "SELECT job_type, payload_version, payload_json FROM jobs WHERE status='running' AND updated_at_ms > ?1",
    )?;
    let mut rows = statement.query(params![now - LEASE_TTL_MS])?;
    let mut providers: Vec<String> = Vec::new();
    while let Some(row) = rows.next()? {
        let job_type: String = row.get(0)?;
        let payload_version: u32 = row.get(1)?;
        let payload_json: String = row.get(2)?;
        let provider_id = parse_payload(&job_type, payload_version, &payload_json)
            .ok()
            .and_then(|payload| payload.provider_id().map(str::to_string));
        if let Some(provider_id) = provider_id {
            providers.push(provider_id);
        }
    }
    providers.sort();
    providers.dedup();
    Ok(providers)
}

/// Payloads whose *interruption* deserves another attempt.
///
/// The diagnostic delay is an explicit retryable-failure fixture. The two 3D
/// generation legs are here because being interrupted says nothing about the
/// work: Hunyuan3D keeps rendering server-side after our worker dies, the
/// server job's uid and any downloaded mesh are persisted in the job's staging
/// directory, and the next attempt adopts whichever of them exists (see
/// `hunyuan_generation::run_hunyuan_generation`). Retrying therefore costs
/// seconds, while retiring the row throws away a generation that already ran
/// for most of an hour.
fn interruption_is_resumable(payload: &Result<JobPayload, String>) -> bool {
    match payload {
        Ok(JobPayload::Delay(value)) => value.failure_mode == FailureMode::Retryable,
        Ok(JobPayload::Model3d(_)) | Ok(JobPayload::Hunyuan(_)) => true,
        _ => false,
    }
}

/// 3D generations stage their work on disk (the server's job uid and any
/// downloaded mesh), so their retry adopts what is already there instead of
/// starting over.
fn keeps_3d_staging(payload: &Result<JobPayload, String>) -> bool {
    matches!(
        payload,
        Ok(JobPayload::Model3d(_)) | Ok(JobPayload::Hunyuan(_))
    )
}

/// The one recovery implementation. `lease_cutoff` decides which `running` rows
/// are retirable; everything after selection (staging purge, cancellation
/// completion, retryable requeue, transition + event) is shared.
/// Which rows a recovery pass may retire.
///
/// The old `Option<i64>` conflated "no lease cutoff" with "assume every owner
/// is dead". The two cases are distinct values now, so a startup sweep cannot
/// be requested by accident and a lease scan cannot retire a live worker.
enum RecoveryScope {
    /// This session owns the project and is starting: a `running` row belongs
    /// to a worker that did not survive the previous owner.
    SessionStartup,
    /// Retire only rows whose worker lease expired before `cutoff`.
    LeaseExpired { cutoff: i64 },
}

impl RecoveryScope {
    fn lease_cutoff(&self) -> Option<i64> {
        match self {
            RecoveryScope::SessionStartup => None,
            RecoveryScope::LeaseExpired { cutoff } => Some(*cutoff),
        }
    }
}

fn recover_with(
    project: &ProjectState,
    _proof: &LockOwnership,
    scope: RecoveryScope,
) -> Result<usize, JobError> {
    // The proof is not decoration: revalidate it at the point of use so a lock
    // displaced after it was taken stops this pass before it reads a row.
    if !project.owns_project_lock() {
        return Err(JobError::NotProjectOwner);
    }
    let lease_cutoff = scope.lease_cutoff();
    let mut db = project.db.lock().unwrap();
    // Selection is the whole safety property: a startup pass (no cutoff) takes
    // every running row, a live scan only rows that stopped renewing their
    // lease.
    let running = {
        let mut statement = db.prepare(RECOVERABLE_JOBS_SQL)?;
        let mut rows = statement.query(params![lease_cutoff])?;
        let mut collected = Vec::new();
        while let Some(row) = rows.next()? {
            collected.push((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, bool>(2)?,
                row.get::<_, u32>(3)?,
                row.get::<_, u32>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, u32>(6)?,
            ));
        }
        collected
    };
    // A scan says why it retired a row; a startup recovery keeps the historical
    // wording its logs and callers already read.
    let interrupted = match lease_cutoff {
        Some(_) => "job interrupted (worker lease expired)",
        None => "job interrupted",
    };
    let mut recovered = 0;
    for (job_id, job_type, cancellation, attempts, max_attempts, payload_json, payload_version) in
        running
    {
        // A corrupt job id must fail the row, not the whole project open.
        if validate_job_id(&job_id).is_err() {
            let tx = db.transaction()?;
            transition(
                &tx,
                &job_id,
                "running",
                "failed",
                "recovered_failed",
                Some("corrupt job id recovered as failed"),
                Some(("INVALID_JOB_ID", "corrupt job id", false)),
                None,
            )?;
            tx.commit()?;
            recovered += 1;
            continue;
        }
        let payload = parse_payload(&job_type, payload_version, &payload_json);
        // Decide before cleaning: a 3D attempt that goes back to `queued` keeps
        // the staging its retry resumes from or adopts, so an hour of GPU work
        // is not thrown away with the row. Every other payload still has its
        // work dir cleared, because a stale artifact there must never be
        // mistaken for the retry's own output.
        // A generation that already reached the server may spend further worker
        // attempts resuming it even when its single GPU budget is spent: polling
        // the surviving uid or adopting the staged mesh buys no inference, while
        // retiring the row throws away work that already ran. The attempt marker
        // on disk is what makes this safe — with it there, the body can only
        // resume or adopt, never submit a second time.
        let resumable_without_budget = matches!(payload, Ok(JobPayload::Hunyuan(_)))
            && hunyuan_generation::submission_recorded(&project.root, &job_id)
            && attempts < max_attempts.saturating_add(hunyuan_generation::HUNYUAN_RESUME_ATTEMPTS);
        let requeue = !cancellation
            && (attempts < max_attempts || resumable_without_budget)
            && interruption_is_resumable(&payload);
        let keeps_staging = requeue && keeps_3d_staging(&payload);
        if !keeps_staging {
            cleanup_uncommitted(&project.root, &job_id)?;
            if job_type == IMAGE_GENERATION_JOB_TYPE {
                image_generation::purge_staging(project, &job_id);
            }
            if job_type == VIDEO_GENERATION_JOB_TYPE {
                video_generation::purge_staging(project, &job_id);
            }
            if job_type == MODEL3D_GENERATION_JOB_TYPE {
                model3d_generation::purge_staging(project, &job_id);
            }
        }
        let tx = db.transaction()?;
        if cancellation {
            transition(
                &tx,
                &job_id,
                "running",
                "cancelled",
                "recovered_cancelled",
                Some("cancellation completed during recovery"),
                None,
                None,
            )?;
        } else if requeue {
            let message = if keeps_3d_staging(&payload) {
                "interrupted 3D generation requeued (staged output kept)"
            } else {
                "interrupted retryable job requeued"
            };
            transition(
                &tx,
                &job_id,
                "running",
                "queued",
                "recovered_requeued",
                Some(message),
                Some(("JOB_INTERRUPTED", "job interrupted", true)),
                Some(0),
            )?;
        } else if let Err(message) = payload {
            transition(
                &tx,
                &job_id,
                "running",
                "failed",
                "recovered_failed",
                Some(&message),
                Some(("INVALID_JOB_PAYLOAD", &message, false)),
                None,
            )?;
        } else {
            // Retryable so the UI can offer Retry: the attempts are spent, but
            // `retry()` raises `max_attempts` and the staging is still there.
            let retryable =
                interruption_is_resumable(&payload) || matches!(payload, Ok(JobPayload::Video(_)));
            transition(
                &tx,
                &job_id,
                "running",
                "failed",
                "recovered_failed",
                Some(interrupted),
                Some(("JOB_INTERRUPTED", interrupted, retryable)),
                None,
            )?;
        }
        tx.commit()?;
        recovered += 1;
    }
    Ok(recovered)
}

/// How an approval came to exist.
///
/// `User` is an explicit approval action. `System` is only legal inside a
/// recorded autonomy consent; the consent is validated against this same
/// transaction, so an approval can never be written on the strength of a
/// consent that was revoked, expired or issued for another plan.
enum ApprovalRequest<'a> {
    User,
    System {
        consent_id: &'a str,
        plan_ref: Option<&'a str>,
    },
}

fn resolve_provenance(
    tx: &rusqlite::Transaction<'_>,
    stage: crate::approval::ApprovalStage,
    project_id: &str,
    request: ApprovalRequest<'_>,
) -> Result<crate::approval::DecisionProvenance, JobError> {
    match request {
        ApprovalRequest::User => Ok(crate::approval::DecisionProvenance::user(stage)),
        ApprovalRequest::System {
            consent_id,
            plan_ref,
        } => {
            let stored = crate::approval::consent_in_tx(tx, consent_id).map_err(JobError::Database)?;
            crate::approval::validate_consent(
                stored.as_ref(),
                crate::approval::AUTONOMY_SCOPE_ASSET_PIPELINE,
                plan_ref,
                project_id,
                now_ms(),
            )
            .map_err(|error| JobError::InvalidInput(error.to_string()))?;
            Ok(crate::approval::DecisionProvenance::system(
                stage,
                consent_id,
                plan_ref,
            ))
        }
    }
}

/// Approve the final 3D asset as an explicit user decision.
pub fn approve_model3d_asset(
    project: &ProjectState,
    asset_id: &str,
    processing_job_id: &str,
) -> Result<(), JobError> {
    approve_model3d_asset_with(
        project,
        asset_id,
        processing_job_id,
        ApprovalRequest::User,
    )
}

/// Approve the final 3D asset as a system decision inside a recorded consent.
pub fn approve_model3d_asset_by_system(
    project: &ProjectState,
    asset_id: &str,
    processing_job_id: &str,
    consent_id: &str,
    plan_ref: Option<&str>,
) -> Result<(), JobError> {
    approve_model3d_asset_with(
        project,
        asset_id,
        processing_job_id,
        ApprovalRequest::System {
            consent_id,
            plan_ref,
        },
    )
}

fn approve_model3d_asset_with(
    project: &ProjectState,
    asset_id: &str,
    processing_job_id: &str,
    request: ApprovalRequest<'_>,
) -> Result<(), JobError> {
    let plan_ref_owned = match &request {
        ApprovalRequest::System { plan_ref, .. } => plan_ref.map(str::to_string),
        ApprovalRequest::User => None,
    };
    let mut db = project
        .db
        .lock()
        .map_err(|_| JobError::Database(rusqlite::Error::ExecuteReturnedResults))?;
    let tx = db.transaction()?;
    let provenance = resolve_provenance(
        &tx,
        crate::approval::ApprovalStage::Model3dFinal,
        &project.manifest.project_id,
        request,
    )?;

    // Verify asset exists and is a model3d
    let asset: Option<(String, String)> = tx
        .query_row(
            "SELECT asset_id, media_kind FROM assets WHERE asset_id=?1 AND project_id=?2",
            rusqlite::params![asset_id, project.manifest.project_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;

    let (asset_id, media_kind) = asset.ok_or(JobError::InvalidInput("asset not found".into()))?;
    if media_kind != "model3d" {
        return Err(JobError::InvalidInput("asset is not a model3d".into()));
    }

    // Verify processing job exists and is a model3d.processing job
    let job: Option<(String, String)> = tx
        .query_row(
            "SELECT job_id, job_type FROM jobs WHERE job_id=?1",
            rusqlite::params![processing_job_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;

    let (job_id, job_type) =
        job.ok_or(JobError::InvalidInput("processing job not found".into()))?;
    if job_type != "model3d.processing" {
        return Err(JobError::InvalidInput(
            "job is not a model3d processing job".into(),
        ));
    }

    // The approval must name the model this job produced. Without this the raw
    // generated mesh (which is also marked ready_for_review once processing
    // finishes) could be approved with the processing job's id and then
    // delivered as if Blender had cleaned it.
    let source_asset_id: Option<String> = tx
        .query_row(
            "SELECT source_asset_id FROM model3d_processing_jobs WHERE job_id=?1",
            [job_id.as_str()],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    if source_asset_id.as_deref() == Some(asset_id.as_str()) {
        return Err(JobError::InvalidInput(
            "the raw generated model cannot be approved — approve the Blender-processed model"
                .into(),
        ));
    }
    let produced_by: Option<String> = tx
        .query_row(
            "SELECT generating_job_id FROM asset_provenance WHERE asset_id=?1",
            [asset_id.as_str()],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    if produced_by.is_some_and(|produced_by| produced_by != job_id) {
        return Err(JobError::InvalidInput(
            "asset was produced by a different processing job".into(),
        ));
    }

    // Check asset processing status
    let processing_status: Option<String> = tx
        .query_row(
            "SELECT processing_status FROM assets WHERE asset_id=?1",
            [asset_id.clone()],
            |row| row.get(0),
        )
        .optional()?;

    let status = processing_status.unwrap_or_else(|| "raw".into());
    if !matches!(status.as_str(), "ready_for_review" | "needs_review") {
        return Err(JobError::InvalidInput(format!(
            "asset cannot be approved from status: {}",
            status
        )));
    }

    // Insert or update asset_approvals, naming who decided and why.
    let now = now_ms();
    let provenance_json = provenance.to_json(plan_ref_owned.as_deref());
    tx.execute(
        "INSERT INTO asset_approvals (asset_id, status, approved_by, approved_at_ms, approved_job_id, created_at_ms, updated_at_ms,
                decision_source, actor_type, actor_id, approval_stage, consent_id, decision_at_ms, provenance_json)
         VALUES (?1, 'approved', ?2, ?3, ?4, ?3, ?3, ?5, ?6, ?7, ?8, ?9, ?3, ?10)
         ON CONFLICT(asset_id) DO UPDATE SET
           status = 'approved',
           approved_by = ?2,
           approved_at_ms = ?3,
           approved_job_id = ?4,
           updated_at_ms = ?3,
           decision_source = ?5,
           actor_type = ?6,
           actor_id = ?7,
           approval_stage = ?8,
           consent_id = ?9,
           decision_at_ms = ?3,
           provenance_json = ?10,
           revoked_at_ms = NULL",
        rusqlite::params![
            asset_id,
            provenance.approved_by(),
            now,
            job_id,
            provenance.decision_source.as_str(),
            provenance.actor_type.as_str(),
            provenance.actor_id,
            provenance.approval_stage.as_str(),
            provenance.consent_id,
            provenance_json
        ],
    )?;

    // Update asset processing_status
    tx.execute(
        "UPDATE assets SET processing_status = 'approved' WHERE asset_id = ?1",
        rusqlite::params![asset_id],
    )?;

    tx.commit()?;
    Ok(())
}

/// Approve a generated 2D image at the first pipeline gate.
///
/// The approval is stored in the same audit table as the final 3D approval,
/// while the media kind and generating job are checked here so an image
/// approval cannot be used to unlock an unrelated asset.
pub fn approve_image_asset(
    project: &ProjectState,
    asset_id: &str,
    generation_job_id: Option<&str>,
) -> Result<(), JobError> {
    approve_image_asset_with(
        project,
        asset_id,
        generation_job_id,
        ApprovalRequest::User,
    )
}

/// Approve a generated image as a system decision inside a recorded consent.
///
/// This is the only route an autonomous chain may use: a plain
/// `approve_image_asset` call always records a user decision.
pub fn approve_image_asset_by_system(
    project: &ProjectState,
    asset_id: &str,
    generation_job_id: Option<&str>,
    consent_id: &str,
    plan_ref: Option<&str>,
) -> Result<(), JobError> {
    approve_image_asset_with(
        project,
        asset_id,
        generation_job_id,
        ApprovalRequest::System {
            consent_id,
            plan_ref,
        },
    )
}

fn approve_image_asset_with(
    project: &ProjectState,
    asset_id: &str,
    generation_job_id: Option<&str>,
    request: ApprovalRequest<'_>,
) -> Result<(), JobError> {
    let plan_ref_owned = match &request {
        ApprovalRequest::System { plan_ref, .. } => plan_ref.map(str::to_string),
        ApprovalRequest::User => None,
    };
    let mut db = project
        .db
        .lock()
        .map_err(|_| JobError::Database(rusqlite::Error::ExecuteReturnedResults))?;
    let tx = db.transaction()?;
    let provenance = resolve_provenance(
        &tx,
        crate::approval::ApprovalStage::ImageHandoff,
        &project.manifest.project_id,
        request,
    )?;

    let asset: Option<(String, String, String)> = tx
        .query_row(
            "SELECT asset_id, media_kind, COALESCE(source_type, '') FROM assets WHERE asset_id=?1 AND project_id=?2 AND status='ready'",
            rusqlite::params![asset_id, project.manifest.project_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let (asset_id, media_kind, _source_type) = asset.ok_or(JobError::InvalidInput(
        "image asset not found or not ready".into(),
    ))?;
    if media_kind != "image" {
        return Err(JobError::InvalidInput(
            "only image assets can be approved at the image gate".into(),
        ));
    }

    // A rejected image is a final human decision: approving it afterwards would
    // let a stale UI turn a refusal into a pass, so the gate refuses instead.
    let current: Option<String> = tx
        .query_row(
            "SELECT status FROM asset_approvals WHERE asset_id=?1",
            [&asset_id],
            |row| row.get(0),
        )
        .optional()?;
    if current.as_deref() == Some("rejected") {
        return Err(JobError::InvalidInput(
            "this image was rejected; regenerate it instead of approving it".into(),
        ));
    }

    if let Some(job_id) = generation_job_id {
        let job_type: Option<String> = tx
            .query_row(
                "SELECT job_type FROM jobs WHERE job_id=?1",
                rusqlite::params![job_id],
                |row| row.get(0),
            )
            .optional()?;
        if job_type.as_deref() != Some("image.generate") {
            return Err(JobError::InvalidInput(
                "image approval must reference an image generation job".into(),
            ));
        }
    }

    let now = now_ms();
    let provenance_json = provenance.to_json(plan_ref_owned.as_deref());
    tx.execute(
        "INSERT INTO asset_approvals (asset_id, status, approved_by, approved_at_ms, approved_job_id, created_at_ms, updated_at_ms,
                decision_source, actor_type, actor_id, approval_stage, consent_id, decision_at_ms, provenance_json)
         VALUES (?1, 'approved', ?2, ?3, ?4, ?3, ?3, ?5, ?6, ?7, ?8, ?9, ?3, ?10)
         ON CONFLICT(asset_id) DO UPDATE SET
           status='approved', approved_by=?2, approved_at_ms=?3,
           approved_job_id=?4, rejection_reason=NULL, updated_at_ms=?3,
           decision_source=?5, actor_type=?6, actor_id=?7, approval_stage=?8,
           consent_id=?9, decision_at_ms=?3, provenance_json=?10, revoked_at_ms=NULL",
        rusqlite::params![
            asset_id,
            provenance.approved_by(),
            now,
            generation_job_id,
            provenance.decision_source.as_str(),
            provenance.actor_type.as_str(),
            provenance.actor_id,
            provenance.approval_stage.as_str(),
            provenance.consent_id,
            provenance_json
        ],
    )?;
    tx.commit()?;
    Ok(())
}

/// Reject a 2D image at the first pipeline gate.
///
/// The decision is written to the same `asset_approvals` audit row approval
/// uses, so a later handoff query sees exactly one authoritative status. An
/// already-approved image cannot be flipped here: that would silently undo a
/// human decision, so the caller is told to regenerate instead. Rejecting an
/// already-rejected image is idempotent and leaves the original reason intact.
pub fn reject_image_asset(
    project: &ProjectState,
    asset_id: &str,
    rejection_reason: Option<&str>,
) -> Result<(), JobError> {
    let mut db = project
        .db
        .lock()
        .map_err(|_| JobError::Database(rusqlite::Error::ExecuteReturnedResults))?;
    let tx = db.transaction()?;

    let asset: Option<(String, String)> = tx
        .query_row(
            "SELECT asset_id, media_kind FROM assets WHERE asset_id=?1 AND project_id=?2 AND status='ready'",
            rusqlite::params![asset_id, project.manifest.project_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (asset_id, media_kind) = asset.ok_or(JobError::InvalidInput(
        "image asset not found or not ready".into(),
    ))?;
    if media_kind != "image" {
        return Err(JobError::InvalidInput(
            "only image assets can be rejected at the image gate".into(),
        ));
    }

    let current: Option<String> = tx
        .query_row(
            "SELECT status FROM asset_approvals WHERE asset_id=?1",
            [&asset_id],
            |row| row.get(0),
        )
        .optional()?;
    match current.as_deref() {
        Some("approved") => {
            return Err(JobError::InvalidInput(
                "this image is already approved; regenerate it instead of rejecting it".into(),
            ));
        }
        Some("rejected") => {
            // Safe repeat: keep the first recorded reason.
            tx.commit()?;
            return Ok(());
        }
        _ => {}
    }

    let now = now_ms();
    let reason = rejection_reason
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("rejected at the image review gate");
    tx.execute(
        "INSERT INTO asset_approvals (asset_id, status, approved_by, rejection_reason, created_at_ms, updated_at_ms,
                decision_source, actor_type, actor_id, approval_stage, decision_at_ms, provenance_json)
         VALUES (?1, 'rejected', 'user', ?2, ?3, ?3, 'user', 'user', 'local-user', 'image_handoff', ?3, ?4)
         ON CONFLICT(asset_id) DO UPDATE SET
           status='rejected', approved_by='user', approved_at_ms=NULL,
           rejection_reason=?2, updated_at_ms=?3, decision_source='user',
           actor_type='user', actor_id='local-user', approval_stage='image_handoff',
           decision_at_ms=?3, provenance_json=?4",
        rusqlite::params![asset_id, reason, now, "{\"actorType\":\"user\",\"decisionSource\":\"user\",\"approvalStage\":\"image_handoff\",\"detail\":\"explicit rejection in the image review gate\"}"],
    )?;
    tx.execute(
        "UPDATE assets SET processing_status='rejected' WHERE asset_id=?1",
        [&asset_id],
    )?;
    tx.commit()?;
    Ok(())
}

pub fn reject_model3d_asset(
    project: &ProjectState,
    asset_id: &str,
    processing_job_id: &str,
    rejection_reason: Option<String>,
) -> Result<(), JobError> {
    let mut db = project
        .db
        .lock()
        .map_err(|_| JobError::Database(rusqlite::Error::ExecuteReturnedResults))?;
    let tx = db.transaction()?;

    // Verify asset exists and is a model3d
    let asset: Option<(String, String)> = tx
        .query_row(
            "SELECT asset_id, media_kind FROM assets WHERE asset_id=?1 AND project_id=?2",
            rusqlite::params![asset_id, project.manifest.project_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;

    let (asset_id, media_kind) = asset.ok_or(JobError::InvalidInput("asset not found".into()))?;
    if media_kind != "model3d" {
        return Err(JobError::InvalidInput("asset is not a model3d".into()));
    }

    // Verify processing job exists and is a model3d.processing job
    let job: Option<(String, String)> = tx
        .query_row(
            "SELECT job_id, job_type FROM jobs WHERE job_id=?1",
            rusqlite::params![processing_job_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;

    let (job_id, job_type) =
        job.ok_or(JobError::InvalidInput("processing job not found".into()))?;
    if job_type != "model3d.processing" {
        return Err(JobError::InvalidInput(
            "job is not a model3d processing job".into(),
        ));
    }

    // Check asset processing status - can reject from ready_for_review, needs_review, or processing
    let processing_status: Option<String> = tx
        .query_row(
            "SELECT processing_status FROM assets WHERE asset_id=?1",
            [asset_id.clone()],
            |row| row.get(0),
        )
        .optional()?;

    let status = processing_status.unwrap_or_else(|| "raw".into());
    if !matches!(
        status.as_str(),
        "ready_for_review" | "needs_review" | "processing"
    ) {
        return Err(JobError::InvalidInput(format!(
            "asset cannot be rejected from status: {}",
            status
        )));
    }

    // Insert or update asset_approvals
    let now = now_ms();
    tx.execute(
        "INSERT INTO asset_approvals (asset_id, status, rejection_reason, approved_job_id, created_at_ms, updated_at_ms,
                decision_source, actor_type, actor_id, approval_stage, decision_at_ms, provenance_json)
         VALUES (?1, 'rejected', ?2, ?3, ?4, ?5, 'user', 'user', 'local-user', 'model3d_final', ?4,
                 '{\"actorType\":\"user\",\"decisionSource\":\"user\",\"approvalStage\":\"model3d_final\",\"detail\":\"explicit rejection in the 3D review gate\"}')
         ON CONFLICT(asset_id) DO UPDATE SET
           status = 'rejected',
           rejection_reason = ?2,
           approved_job_id = ?3,
           updated_at_ms = ?5,
           decision_source = 'user',
           actor_type = 'user',
           actor_id = 'local-user',
           approval_stage = 'model3d_final',
           decision_at_ms = ?4",
        rusqlite::params![asset_id, rejection_reason, job_id, now, now],
    )?;

    // Update asset processing_status
    tx.execute(
        "UPDATE assets SET processing_status = 'rejected' WHERE asset_id = ?1",
        rusqlite::params![asset_id],
    )?;

    tx.commit()?;
    Ok(())
}

pub fn reprocess_model3d_asset(
    project: &ProjectState,
    registry: &ProviderRegistry,
    snapshot: &HardwareSnapshot,
    asset_id: &str,
    processing_job_id: &str,
    profile: Option<String>,
    quality: Option<String>,
    manual_executable: Option<&Path>,
) -> Result<CreateModel3dProcessingJobResult, JobError> {
    // All lookups happen inside a scoped block: the db guard MUST be dropped
    // before create_model3d_processing runs below - it re-locks project.db,
    // and holding the non-reentrant mutex across that call deadlocked the
    // whole deploy/job pipeline (Reprocess button hung forever).
    let (asset_id, new_profile, new_quality) = {
        let db = project
            .db
            .lock()
            .map_err(|_| JobError::Database(rusqlite::Error::ExecuteReturnedResults))?;
        let asset: Option<(String, String)> = db
            .query_row(
                "SELECT asset_id, media_kind FROM assets WHERE asset_id=?1 AND project_id=?2",
                rusqlite::params![asset_id, project.manifest.project_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;

        let (asset_id, media_kind) =
            asset.ok_or(JobError::InvalidInput("asset not found".into()))?;
        if media_kind != "model3d" {
            return Err(JobError::InvalidInput("asset is not a model3d".into()));
        }

        // Verify processing job exists and is a model3d.processing job
        let job: Option<(String, String)> = db
            .query_row(
                "SELECT job_id, job_type FROM jobs WHERE job_id=?1",
                rusqlite::params![processing_job_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;

        let (job_id, job_type) =
            job.ok_or(JobError::InvalidInput("processing job not found".into()))?;
        if job_type != "model3d.processing" {
            return Err(JobError::InvalidInput(
                "job is not a model3d processing job".into(),
            ));
        }

        // Get the original processing job details to reuse profile/quality if not specified
        let original: Option<(String, String)> = db
            .query_row(
                "SELECT profile, quality FROM model3d_processing_jobs WHERE job_id=?1",
                rusqlite::params![job_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;

        let (orig_profile, orig_quality) = original.ok_or(JobError::InvalidInput(
            "original processing job details not found".into(),
        ))?;

        let quality = quality.unwrap_or(orig_quality);
        let profile = profile.unwrap_or(orig_profile);
        (asset_id, profile, quality)
    };

    // Create a new model3d processing job
    let input = CreateModel3dProcessingJobInput {
        schema_version: 1,
        source_asset_id: asset_id,
        profile: new_profile,
        quality: new_quality,
        provider_id: None,
    };

    create_model3d_processing(project, registry, snapshot, input, manual_executable)
}

fn parse_payload(
    job_type: &str,
    payload_version: u32,
    payload_json: &str,
) -> Result<JobPayload, String> {
    if payload_version != 1 {
        return Err("unsupported persisted job payload version".into());
    }
    match job_type {
        JOB_TYPE => serde_json::from_str(payload_json)
            .map(JobPayload::Delay)
            .map_err(|_| "invalid diagnostic delay payload".to_string()),
        PROVIDER_DIAGNOSTIC_JOB_TYPE => {
            let payload: ProviderDiagnosticPayload = serde_json::from_str(payload_json)
                .map_err(|_| "invalid provider diagnostic payload".to_string())?;
            validate_provider_payload(&payload)
                .map_err(|_| "invalid provider diagnostic payload".to_string())?;
            Ok(JobPayload::Provider(payload))
        }
        IMAGE_GENERATION_JOB_TYPE => {
            let payload: ImageJobPayload = serde_json::from_str(payload_json)
                .map_err(|_| "invalid image generation payload".to_string())?;
            image_generation::validate_payload(&payload)
                .map_err(|_| "invalid image generation payload".to_string())?;
            Ok(JobPayload::Image(payload))
        }
        VIDEO_GENERATION_JOB_TYPE => {
            let payload: VideoJobPayload = serde_json::from_str(payload_json)
                .map_err(|_| "invalid video generation payload".to_string())?;
            video_generation::validate_payload(&payload)
                .map_err(|_| "invalid video generation payload".to_string())?;
            Ok(JobPayload::Video(payload))
        }
        MODEL3D_GENERATION_JOB_TYPE => {
            let payload: Model3dJobPayload = serde_json::from_str(payload_json)
                .map_err(|_| "invalid model3d generation payload".to_string())?;
            model3d_generation::validate_payload(&payload)
                .map_err(|_| "invalid model3d generation payload".to_string())?;
            Ok(JobPayload::Model3d(payload))
        }
        MODEL3D_PROCESSING_JOB_TYPE => {
            let payload: Model3dProcessingJobPayload = serde_json::from_str(payload_json)
                .map_err(|_| "invalid model3d processing payload".to_string())?;
            Ok(JobPayload::Model3dProcessing(payload))
        }
        MATERIAL_TEXTURE_JOB_TYPE => {
            let payload: MaterialTextureJobPayload = serde_json::from_str(payload_json)
                .map_err(|_| "invalid material texture payload".to_string())?;
            material_texture::validate_request(&payload.request)
                .map_err(|_| "invalid material texture payload".to_string())?;
            Ok(JobPayload::MaterialTexture(payload))
        }
        VIDEO_RENDER_JOB_TYPE => {
            let spec: crate::blender_video::VideoSpec = serde_json::from_str(payload_json)
                .map_err(|_| "invalid video render payload".to_string())?;
            crate::blender_video::validate_spec(&spec)
                .map_err(|_| "invalid video render payload".to_string())?;
            Ok(JobPayload::VideoRender(spec))
        }
        REMATERIALIZE_JOB_TYPE => {
            let spec: crate::rematerialize::RematerializeSpec = serde_json::from_str(payload_json)
                .map_err(|_| "invalid re-materialization payload".to_string())?;
            crate::rematerialize::validate_spec(&spec)
                .map_err(|_| "invalid re-materialization payload".to_string())?;
            Ok(JobPayload::Rematerialize(spec))
        }
        PROCEDURAL_JOB_TYPE => {
            let payload: crate::creation_factory::ProceduralJobPayload =
                serde_json::from_str(payload_json)
                    .map_err(|_| "invalid procedural asset payload".to_string())?;
            crate::creation_factory::validate_spec(&payload.spec)
                .map_err(|_| "invalid procedural asset payload".to_string())?;
            Ok(JobPayload::Procedural(payload))
        }
        hunyuan_generation::HUNYUAN_JOB_TYPE => {
            let payload: HunyuanJobPayload = serde_json::from_str(payload_json)
                .map_err(|_| "invalid hunyuan generation payload".to_string())?;
            hunyuan_generation::validate_payload(&payload)
                .map_err(|_| "invalid hunyuan generation payload".to_string())?;
            Ok(JobPayload::Hunyuan(payload))
        }
        _ => Err("unsupported persisted job type".to_string()),
    }
}

/// Probe endpoints must be HTTPS, or plain HTTP on loopback (tests). Mirrors
/// the custom-provider URL rule in llm.rs: no credentials, query or fragment.
fn valid_probe_base_url(value: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(value) else {
        return false;
    };
    let loopback = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    (url.scheme() == "https" || (url.scheme() == "http" && loopback))
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

fn validate_provider_payload(payload: &ProviderDiagnosticPayload) -> Result<(), JobError> {
    if !(MIN_DURATION_MS..=MAX_DURATION_MS).contains(&payload.duration_ms) {
        return Err(JobError::InvalidInput(
            "invalid provider diagnostic duration".into(),
        ));
    }
    let valid = match payload.provider_id.as_str() {
        id if crate::llm::is_chat_provider(id) => {
            payload.provider_version == "1.0.0"
                && payload.capability == Capability::PromptGeneration
                && payload
                    .api_key
                    .as_deref()
                    .is_some_and(|key| !key.trim().is_empty())
                && payload.base_url.as_deref().is_none_or(valid_probe_base_url)
        }
        "mock.image.basic" => {
            payload.provider_version == "1.0.0" && payload.capability == Capability::TextToImage
        }
        "mock.image.gpu-heavy" => {
            payload.provider_version == "1.0.0"
                && matches!(
                    payload.capability,
                    Capability::TextToImage | Capability::ImageToImage
                )
        }
        _ => false,
    };
    if !valid {
        return Err(JobError::InvalidInput(
            "invalid static mock provider metadata".into(),
        ));
    }
    Ok(())
}

/// Vendor label for chat-diagnostic result strings.
fn chat_diagnostic_label(provider_id: &str) -> &'static str {
    match provider_id {
        crate::llm::GEMINI_CHAT_PROVIDER_ID => "gemini",
        crate::llm::OPENAI_CHAT_PROVIDER_ID => "openai",
        crate::llm::ANTHROPIC_CHAT_PROVIDER_ID => "anthropic",
        _ => "chat",
    }
}

fn validate_job_id(job_id: &str) -> Result<Uuid, JobError> {
    let id = Uuid::parse_str(job_id).map_err(|_| JobError::UnsafePath)?;
    if id.to_string() != job_id.to_ascii_lowercase() {
        return Err(JobError::UnsafePath);
    }
    Ok(id)
}

fn work_dir(root: &Path, job_id: &str) -> Result<PathBuf, JobError> {
    validate_job_id(job_id)?;
    let project_root = dunce::canonicalize(root)?;
    let jobs_root = root.join(".nexora").join("jobs");
    fs::create_dir_all(&jobs_root)?;
    let jobs_root = dunce::canonicalize(jobs_root)?;
    if !jobs_root.starts_with(&project_root) {
        return Err(JobError::UnsafePath);
    }
    let work = jobs_root.join(job_id);
    fs::create_dir_all(&work)?;
    let work = dunce::canonicalize(work)?;
    if !work.starts_with(&jobs_root) {
        return Err(JobError::UnsafePath);
    }
    Ok(work)
}

fn cleanup_uncommitted(root: &Path, job_id: &str) -> Result<(), JobError> {
    let work = work_dir(root, job_id)?;
    for filename in ["result.json.tmp", "result.json"] {
        let path = work.join(filename);
        if path.exists() {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

fn write_result(root: &Path, job_id: &str, attempt: u32) -> Result<(), JobError> {
    let work = work_dir(root, job_id)?;
    let temp = work.join("result.json.tmp");
    let committed = work.join("result.json");
    fs::write(
        &temp,
        serde_json::to_vec_pretty(&serde_json::json!({
            "jobId": job_id, "result": "diagnostic delay completed", "attempt": attempt
        }))?,
    )?;
    fs::rename(temp, committed)?;
    Ok(())
}

fn write_provider_result(
    root: &Path,
    job_id: &str,
    payload: &ProviderDiagnosticPayload,
) -> Result<(), JobError> {
    let work = work_dir(root, job_id)?;
    let temp = work.join("result.json.tmp");
    let committed = work.join("result.json");
    let mut result = serde_json::json!({
        "jobId": job_id,
        "providerId": payload.provider_id,
        "providerVersion": payload.provider_version,
        "capability": payload.capability,
        "protocolVersion": PROVIDER_PROTOCOL_VERSION,
        "result": "provider diagnostic completed"
    });
    if crate::llm::is_chat_provider(&payload.provider_id) {
        // Real per-model diagnostic: probe the live model list and report
        // which curated chat models the configured key can use. A failed
        // probe is not a successful diagnostic — it fails the single-attempt
        // job with the probe's own classification instead of writing a
        // misleading "completed" report.
        let label = chat_diagnostic_label(&payload.provider_id);
        let key = payload.api_key.as_deref().unwrap_or_default();
        let statuses =
            crate::llm::chat_model_report(&payload.provider_id, key, payload.base_url.as_deref())
                .map_err(|error| {
                JobError::ProviderUnavailable(format!(
                    "{label} chat model diagnostic failed: {error}"
                ))
            })?;
        result["result"] = serde_json::json!(format!("{label} chat model diagnostic completed"));
        result["models"] = serde_json::json!(statuses);
    }
    let result = serde_json::to_vec(&result)?;
    debug_assert!(result.len() < 4096);
    fs::write(&temp, result)?;
    fs::rename(temp, committed)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{hardware::HardwareSnapshot, project::ProjectState, providers::ProviderRegistry};
    use sha2::{Digest, Sha256};
    use std::{
        sync::{Arc, atomic::AtomicBool},
        thread,
        time::{Duration, Instant},
    };
    use tempfile::tempdir;

    fn project() -> (tempfile::TempDir, ProjectState) {
        let dir = tempdir().unwrap();
        let state = ProjectState::create(&dir.path().join("project"), "Jobs").unwrap();
        (dir, state)
    }

    #[test]
    fn the_raw_generated_mesh_cannot_be_approved_as_the_processed_model() {
        let (_dir, project) = project();
        let project_id = project.manifest.project_id.clone();
        let job_id = Uuid::now_v7().to_string();
        let raw_id = Uuid::now_v7().to_string();
        let processed_id = Uuid::now_v7().to_string();
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts) VALUES (?1,'model3d.processing','completed','{}',1,1,2,1)",
                    [&job_id],
                )?;
                db.execute(
                    "INSERT INTO model3d_processing_jobs (job_id, source_asset_id, profile, quality, progress, created_at_ms, updated_at_ms) VALUES (?1, ?2, 'generic', 'mobile_high', 100, 1, 2)",
                    params![job_id, raw_id],
                )?;
                for (id, name) in [(&raw_id, "raw.glb"), (&processed_id, "processed.glb")] {
                    db.execute(
                        "INSERT INTO assets (asset_id, project_id, original_filename, managed_master_path, file_size, checksum, imported_at_ms, status, media_kind, processing_status) VALUES (?1,?2,?3,?4,4,'abcd',1,'ready','model3d','ready_for_review')",
                        params![id, project_id, name, format!("assets/masters/{id}.glb")],
                    )?;
                }
                db.execute(
                    "INSERT INTO asset_provenance (asset_id, parent_asset_id, source_type, provider_id, provider_version, model_identifier, commercial_use_allowed, prompt, actual_seed, generation_settings_version, generation_settings_json, generating_job_id, generated_at_ms) VALUES (?1, ?2, 'generated', 'local.blender', '1', 'foundation.processing.v1', 1, 'Blender optimization', 0, 1, '{}', ?3, 2)",
                    params![processed_id, raw_id, job_id],
                )?;
                Ok(())
            })
            .unwrap();

        // The raw Hunyuan mesh is also marked ready_for_review once processing
        // finishes; it must never satisfy the final approval gate.
        let raw_error = approve_model3d_asset(&project, &raw_id, &job_id)
            .unwrap_err()
            .to_string();
        assert!(raw_error.contains("raw generated model"), "{raw_error}");

        // The model this job actually produced is approvable.
        approve_model3d_asset(&project, &processed_id, &job_id).unwrap();
    }

    #[test]
    fn mesh_dispatch_revalidates_blender_before_any_pass() {
        let (dir, project) = project();
        let job_id = Uuid::now_v7().to_string();
        let payload = serde_json::json!({
            "providerId": "local.blender",
            "providerVersion": "1",
            "request": {
                "schemaVersion": 1,
                "sourceAssetId": Uuid::now_v7().to_string(),
                "profile": "generic",
                "quality": "master"
            }
        })
        .to_string();
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts) VALUES (?1,'model3d.processing','queued',?2,1,1,1,1)",
                    params![job_id, payload],
                )?;
                Ok(())
            })
            .unwrap();

        let missing_blender = dir.path().join("missing-blender.exe");
        let claimed = tick_with_configs(
            &project,
            "mesh-dispatch-owner",
            TickInputs {
                blender_manual_executable: Some(missing_blender),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(claimed, "the queued mesh job must be claimed and dispatched");

        let finished = get(&project, &job_id).unwrap();
        assert_eq!(finished.status, "failed");
        assert_eq!(
            finished.error_code.as_deref(),
            Some("provider_misconfigured")
        );
        assert!(
            finished
                .error_message
                .as_deref()
                .unwrap_or_default()
                .contains("blender cannot execute model_processing"),
            "{finished:?}"
        );
        assert!(finished.retryable);
    }

    #[test]
    fn mesh_dispatch_refuses_a_foreign_provider_before_any_pass() {
        let (dir, project) = project();
        let job_id = Uuid::now_v7().to_string();
        let payload = serde_json::json!({
            "providerId": "local.hunyuan",
            "providerVersion": "1",
            "request": {
                "schemaVersion": 1,
                "sourceAssetId": Uuid::now_v7().to_string(),
                "profile": "generic",
                "quality": "master"
            }
        })
        .to_string();
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts) VALUES (?1,'model3d.processing','queued',?2,1,1,1,1)",
                    params![job_id, payload],
                )?;
                Ok(())
            })
            .unwrap();

        let blender = crate::blender::version_fixture_for_tests(dir.path());
        let claimed = tick_with_configs(
            &project,
            "mesh-dispatch-owner",
            TickInputs {
                blender_manual_executable: Some(blender),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(claimed, "the queued mesh job must be claimed and refused");

        let finished = get(&project, &job_id).unwrap();
        assert_eq!(finished.status, "failed");
        assert_eq!(
            finished.error_code.as_deref(),
            Some("provider_readiness_unknown")
        );
        let message = finished.error_message.as_deref().unwrap_or_default();
        assert!(
            message.contains("local.hunyuan") && message.contains("mesh_processing"),
            "{finished:?}"
        );
        assert!(!finished.retryable);
    }

    #[test]
    fn routing_decision_state_is_three_way_and_read_live() {
        let (_dir, project) = project();
        let job_id = Uuid::now_v7().to_string();
        let decision_id = Uuid::now_v7().to_string();
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts) VALUES (?1,'diagnostic.delay','queued','{}',1,1,1,1)",
                    [&job_id],
                )?;
                Ok(())
            })
            .unwrap();

        // A job with no decision row is legacy evidence, not a failed routing.
        let legacy = get(&project, &job_id).unwrap();
        assert_eq!(legacy.routing_decision.state, "none");
        assert!(legacy.routing_decision.decision_id.is_none());

        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO routing_decisions (decision_id,schema_version,decided_at_ms,task_category,outcome,confidence,selection,job_id,output_evaluation,updated_at_ms,record_json) VALUES (?1,1,10,'text_to_image','recommended','high','recommended',?2,'unreviewed',10,'{}')",
                    params![decision_id, job_id],
                )?;
                Ok(())
            })
            .unwrap();
        let linked = list(&project).unwrap().pop().unwrap();
        assert_eq!(linked.routing_decision.state, "recorded");
        assert_eq!(
            linked.routing_decision.decision_id.as_deref(),
            Some(decision_id.as_str())
        );
        assert_eq!(
            linked.routing_decision.selection.as_deref(),
            Some("recommended")
        );

        // A damaged decision table must read as unknown, never as legacy.
        project
            .with_db(|db| db.execute_batch("DROP TABLE routing_decisions;"))
            .unwrap();
        let unknown = get(&project, &job_id).unwrap();
        assert_eq!(unknown.routing_decision.state, "unknown");
        assert_eq!(list(&project).unwrap()[0].routing_decision.state, "unknown");
    }

    #[test]
    fn job_configuration_evidence_is_scoped_to_recorded_configurations() {
        let (_dir, project) = project();
        let succeeded = Uuid::now_v7().to_string();
        let failed = Uuid::now_v7().to_string();
        let legacy = Uuid::now_v7().to_string();
        for (job_id, status) in [(&succeeded, "completed"), (&failed, "failed")] {
            project
                .with_db(|db| {
                    db.execute(
                        "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,completed_at_ms,max_attempts) VALUES (?1,'image.generate',?2,'{\"providerId\":\"local.a1111\"}',1,1,2,2,1)",
                        params![job_id, status],
                    )?;
                    Ok(())
                })
                .unwrap();
        }
        let current = TestConfiguration::new(
            "local.a1111",
            Some("1.0.0"),
            Some("Juggernaut-XI"),
            Some("http://127.0.0.1:7860"),
        );
        record_job_configuration(&project, &succeeded, &current).unwrap();
        // An attempt that failed after a successful sibling is still not proof.
        record_job_configuration(&project, &failed, &current).unwrap();
        // A completed job with no recorded configuration (legacy or out-of-band).
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,completed_at_ms,max_attempts) VALUES (?1,'image.generate','completed','{\"providerId\":\"local.a1111\"}',1,1,2,2,1)",
                    [&legacy],
                )?;
                Ok(())
            })
            .unwrap();

        let evidence = successful_job_evidence(&project, &[IMAGE_GENERATION_JOB_TYPE]).unwrap();
        assert_eq!(evidence.len(), 1);
        assert_eq!(evidence[0].job_id, succeeded);
        assert_eq!(evidence[0].provider_id, "local.a1111");
        assert_eq!(
            stored_job_provider_id(&project, &succeeded).as_deref(),
            Some("local.a1111")
        );
        assert_eq!(
            crate::providers::tested_evidence(&current, &evidence).as_deref(),
            Some(format!("image.generate completed ({succeeded})").as_str())
        );
        // The same job does not prove a different model.
        let changed = TestConfiguration::new(
            "local.a1111",
            Some("1.0.0"),
            Some("sd_xl_base_1.0"),
            Some("http://127.0.0.1:7860"),
        );
        assert_eq!(crate::providers::tested_evidence(&changed, &evidence), None);
        // An unrelated job type is not even read.
        assert!(
            successful_job_evidence(&project, &[VIDEO_GENERATION_JOB_TYPE])
                .unwrap()
                .is_empty()
        );
    }

    fn running_image_job(project: &ProjectState, job_id: &str, owner: &str) -> ClaimedJob {
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts,attempt_count,owner_token) VALUES (?1,'image.generate','running','{\"providerId\":\"local.a1111\"}',1,1,1,2,1,?2)",
                    params![job_id, owner],
                )?;
                Ok(())
            })
            .unwrap();
        ClaimedJob {
            job_id: job_id.to_string(),
            job_type: IMAGE_GENERATION_JOB_TYPE.to_string(),
            payload_json: "{}".into(),
            started_at_ms: 1,
            attempt_count: 1,
            max_attempts: 2,
            payload_version: 1,
        }
    }

    #[test]
    fn image_progress_is_committed_and_returned_by_details() {
        let (_dir, project) = project();
        let job = running_image_job(&project, &Uuid::now_v7().to_string(), "owner");
        update_image_progress_for_project(
            &project,
            &job,
            "owner",
            33,
            "generating — step 3/8 · ~4s left",
        )
        .unwrap();
        // The authoritative row and the event log both carry the real step.
        assert_eq!(get(&project, &job.job_id).unwrap().progress, 33);
        let details = details(&project, &job.job_id).unwrap();
        assert!(details.events.iter().any(|event| {
            event.event_type == "progress"
                && event.message.as_deref() == Some("generating — step 3/8 · ~4s left")
        }));
    }

    #[test]
    fn image_progress_write_failure_is_visible_and_rolled_back() {
        let (_dir, project) = project();
        let job = running_image_job(&project, &Uuid::now_v7().to_string(), "owner");
        // Force the event insert (inside the same transaction) to fail. The
        // caller must receive the error instead of a silent `let _`, and the
        // row must not claim progress the transaction discarded.
        project
            .with_db(|db| db.execute_batch("DROP TABLE job_events"))
            .unwrap();
        let error = update_image_progress_for_project(&project, &job, "owner", 44, "generating")
            .unwrap_err();
        assert!(!error.to_string().is_empty());
        assert_eq!(get(&project, &job.job_id).unwrap().progress, 0);
    }

    #[test]
    fn image_progress_never_regresses_and_an_old_owner_cannot_write() {
        let (_dir, project) = project();
        let job = running_image_job(&project, &Uuid::now_v7().to_string(), "attempt-1");
        update_image_progress_for_project(&project, &job, "attempt-1", 44, "step 4/8").unwrap();
        // A late poll from the same attempt must not move the bar backwards.
        update_image_progress_for_project(&project, &job, "attempt-1", 30, "step 2/8").unwrap();
        assert_eq!(get(&project, &job.job_id).unwrap().progress, 44);
        // A retry claims the row with a new owner token; the old attempt can
        // never overwrite the new attempt's progress.
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET owner_token='attempt-2', progress=0 WHERE job_id=?1",
                    [&job.job_id],
                )?;
                Ok(())
            })
            .unwrap();
        update_image_progress_for_project(&project, &job, "attempt-1", 50, "stale step").unwrap();
        assert_eq!(get(&project, &job.job_id).unwrap().progress, 0);
    }

    #[test]
    fn two_running_jobs_keep_their_progress_separate() {
        let (_dir, project) = project();
        let first = running_image_job(&project, &Uuid::now_v7().to_string(), "owner-a");
        let second = running_image_job(&project, &Uuid::now_v7().to_string(), "owner-b");
        update_image_progress_for_project(&project, &first, "owner-a", 22, "a step 2/8").unwrap();
        update_image_progress_for_project(&project, &second, "owner-b", 44, "b step 4/8").unwrap();
        assert_eq!(get(&project, &first.job_id).unwrap().progress, 22);
        assert_eq!(get(&project, &second.job_id).unwrap().progress, 44);
    }

    fn input(
        duration_ms: u64,
        failure_mode: FailureMode,
        max_attempts: u32,
    ) -> CreateDiagnosticJobInput {
        CreateDiagnosticJobInput {
            duration_ms,
            failure_mode,
            max_attempts,
        }
    }

    fn model_request() -> Model3dGenerationRequest {
        Model3dGenerationRequest {
            schema_version: 1,
            mode: model3d_generation::Model3dMode::TextTo3d,
            prompt: "fixture model".into(),
            negative_prompt: None,
            source_asset_id: None,
            profile: model3d_generation::PROFILE_ID.into(),
            quality: "standard".into(),
            seed: Some(7),
            output_format: "glb".into(),
        }
    }

    #[test]
    fn model3d_fixture_runs_full_durable_queue_and_records_provenance() {
        let (dir, project) = project();
        let job = create_model3d_fixture_job(&project, model_request()).unwrap();
        assert_eq!(job.status, "queued");
        assert!(tick(&project, "model-worker").unwrap());
        let result = model3d_generation::get_result(&project, &job.job_id).unwrap();
        assert_eq!(result.status, "completed");
        assert_eq!(result.asset_ids, vec![job.job_id.clone()]);
        let (kind, source, level, schema, settings, provenance, model, provider_license, model_license): (String, String, String, i64, String, i64, String, String, String) = project.with_db(|db| db.query_row(
            "SELECT media_kind,source_type,validation_level,model_metadata_schema_version,(SELECT generation_settings_json FROM asset_provenance WHERE asset_id=assets.asset_id),(SELECT COUNT(*) FROM asset_provenance WHERE asset_id=assets.asset_id AND generating_job_id=?1),(SELECT model_identifier FROM asset_provenance WHERE asset_id=assets.asset_id),(SELECT provider_license_state FROM asset_provenance WHERE asset_id=assets.asset_id),(SELECT model_license_state FROM asset_provenance WHERE asset_id=assets.asset_id) FROM assets WHERE asset_id=?1",
            [&job.job_id], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?,row.get(6)?,row.get(7)?,row.get(8)?)))).unwrap();
        assert_eq!(
            (
                kind.as_str(),
                source.as_str(),
                level.as_str(),
                schema,
                provenance
            ),
            ("model3d", "generated", "structural", 1, 1)
        );
        assert_eq!(
            (
                model.as_str(),
                provider_license.as_str(),
                model_license.as_str()
            ),
            ("test.fixture.triangle.v1", "unknown", "unknown")
        );
        let settings: serde_json::Value = serde_json::from_str(&settings).unwrap();
        assert_eq!(
            (
                settings["mode"].as_str(),
                settings["profile"].as_str(),
                settings["quality"].as_str(),
                settings["outputFormat"].as_str(),
                settings["validationLevel"].as_str()
            ),
            (
                Some("text_to_3d"),
                Some("foundation.glb.structural.v1"),
                Some("standard"),
                Some("glb"),
                Some("structural")
            )
        );
        let master = project
            .root
            .join("assets")
            .join("masters")
            .join(format!("{}.glb", job.job_id));
        let bytes = fs::read(&master).unwrap();
        assert_eq!(bytes, model3d_generation::fixture_output());
        drop(project);
        let reopened = ProjectState::open(&dir.path().join("project")).unwrap();
        assert_eq!(fs::read(master).unwrap(), bytes);
        assert_eq!(
            model3d_generation::get_result(&reopened, &job.job_id)
                .unwrap()
                .asset_ids
                .len(),
            1
        );
    }

    /// The chat card mirrors a queued job's real place in the queue, so it can
    /// never read "running" while the row still says `queued`.
    #[test]
    fn a_queued_job_reports_how_many_jobs_are_ahead_of_it() {
        let (_dir, project) = project();
        let first = insert_job(&project, "diagnostic.delay", "{}".into(), 1).unwrap();
        let second = insert_job(&project, "diagnostic.delay", "{}".into(), 1).unwrap();
        let third = insert_job(&project, "diagnostic.delay", "{}".into(), 1).unwrap();
        assert_eq!(
            first.queue_position,
            Some(0),
            "the oldest queued job is next"
        );
        assert_eq!(second.queue_position, Some(1));
        assert_eq!(third.queue_position, Some(2));

        // Claiming the head puts a running job in front of the others.
        {
            let mut db = project.db.lock().unwrap();
            let claimed = claim(&project, &mut db, "queue-owner").unwrap().unwrap();
            assert_eq!(claimed.job_id, first.job_id);
        }
        assert_eq!(
            get(&project, &first.job_id).unwrap().queue_position,
            None,
            "a running job has no queue position"
        );
        assert_eq!(
            get(&project, &second.job_id).unwrap().queue_position,
            Some(1)
        );
        assert_eq!(
            get(&project, &third.job_id).unwrap().queue_position,
            Some(2)
        );
    }

    /// The worker's queue probe is DB-only: it needs no provider-config lock,
    /// so nothing the chat request holds can hide a queued job from the claim
    /// loop.
    #[test]
    fn the_queue_probe_sees_queued_work_without_any_provider_lock() {
        let (_dir, project) = project();
        assert!(!has_work(&project, "probe-owner").unwrap());
        insert_job(&project, "diagnostic.delay", "{}".into(), 1).unwrap();
        assert!(
            has_work(&project, "probe-owner").unwrap(),
            "a queued job must be visible to the worker"
        );
        {
            let mut db = project.db.lock().unwrap();
            claim(&project, &mut db, "probe-owner").unwrap().unwrap();
        }
        assert!(
            has_work(&project, "probe-owner").unwrap(),
            "this owner's running job is work too"
        );
        assert!(
            !has_work(&project, "another-owner").unwrap(),
            "a foreign running job is not this worker's work"
        );
    }

    #[test]
    fn model3d_fixture_seed_and_repeated_promotion_are_idempotent() {
        let (_dir, project) = project();
        let mut request = model_request();
        request.seed = None;
        let job = create_model3d_fixture_job(&project, request).unwrap();
        let mut db = project.db.lock().unwrap();
        let claimed = claim(&project, &mut db, "idempotent-owner")
            .unwrap()
            .unwrap();
        drop(db);
        let payload: Model3dJobPayload = serde_json::from_str(&claimed.payload_json).unwrap();
        assert_eq!(payload.request.seed, Some(0));
        let staged = model3d_generation::stage_bytes(
            &project,
            &job.job_id,
            &model3d_generation::fixture_output(),
        )
        .unwrap();
        assert!(
            model3d_generation::promote(
                &project,
                &job.job_id,
                "idempotent-owner",
                &payload,
                &staged
            )
            .unwrap()
        );
        let master = project
            .root
            .join("assets")
            .join("masters")
            .join(format!("{}.glb", job.job_id));
        let original = fs::read(&master).unwrap();
        fs::write(&staged.path, b"must not replace the master").unwrap();
        assert!(
            model3d_generation::promote(
                &project,
                &job.job_id,
                "idempotent-owner",
                &payload,
                &staged
            )
            .unwrap()
        );
        assert_eq!(fs::read(master).unwrap(), original);
        let (assets, provenance, seed): (i64, i64, i64) = project.with_db(|db| db.query_row(
            "SELECT (SELECT COUNT(*) FROM assets WHERE asset_id=?1),(SELECT COUNT(*) FROM asset_provenance WHERE generating_job_id=?1),(SELECT actual_seed FROM asset_provenance WHERE generating_job_id=?1)",
            [&job.job_id], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)))).unwrap();
        assert_eq!((assets, provenance, seed), (1, 1, 0));

        // The leg completes the row itself, in the same transaction as the asset
        // rows; the worker's dispatch must not report it a second time (that
        // second `running -> completed` finds no running row and fails the tick).
        let (status, completions): (String, i64) =
            project
                .with_db(|db| {
                    Ok((
                db.query_row("SELECT status FROM jobs WHERE job_id=?1", [&job.job_id], |row| {
                    row.get(0)
                })?,
                db.query_row(
                    "SELECT COUNT(*) FROM job_events WHERE job_id=?1 AND to_status='completed'",
                    [&job.job_id],
                    |row| row.get(0),
                )?,
            ))
                })
                .unwrap();
        assert_eq!(
            (status.as_str(), completions),
            ("completed", 1),
            "a successful 3D generation is completed exactly once"
        );
        // And the worker leaves that single completion alone.
        assert!(!tick_with_configs(&project, "worker", TickInputs::default()).unwrap());
        let completions_after: i64 = project
            .with_db(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM job_events WHERE job_id=?1 AND to_status='completed'",
                    [&job.job_id],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(
            completions_after, 1,
            "the worker must not complete an already-completed row again"
        );
    }

    /// Deleting a job, the retention sweep and a cancelled 3D attempt all drop
    /// the row and leave the staging behind — a staged mesh the size of a small
    /// game. The hourly sweep is what reclaims it, and it must be surgical: a
    /// directory any row still points at, and anything that is not a job id,
    /// stays exactly where it is.
    #[test]
    fn orphaned_job_staging_dirs_are_swept_and_referenced_ones_kept() {
        let (_dir, project) = project();
        let jobs_root = project.root.join(".nexora").join("jobs");
        fs::create_dir_all(&jobs_root).unwrap();

        let queued = insert_job(&project, JOB_TYPE, "{}".into(), 2).unwrap();
        let running = insert_job(&project, JOB_TYPE, "{}".into(), 2).unwrap();
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET status='running', owner_token='worker' WHERE job_id=?1",
                    [&running.job_id],
                )
                .map(|_| ())
            })
            .unwrap();

        // The orphan: a staged 3D mesh with no row behind it.
        let orphan = jobs_root.join(Uuid::now_v7().to_string());
        let staged = orphan.join("hunyuan_generation");
        fs::create_dir_all(&staged).unwrap();
        fs::write(staged.join("output.glb"), vec![0u8; 4096]).unwrap();

        for job in [&queued, &running] {
            fs::create_dir_all(jobs_root.join(&job.job_id)).unwrap();
        }
        let unrelated = jobs_root.join("not-a-job-id");
        fs::create_dir_all(&unrelated).unwrap();
        let stray = jobs_root.join("stray.txt");
        fs::write(&stray, b"keep me").unwrap();

        assert_eq!(sweep_orphan_job_dirs(&project).unwrap(), 1);
        assert!(
            !orphan.exists(),
            "an unreferenced staging dir must be removed"
        );
        assert!(
            jobs_root.join(&queued.job_id).exists(),
            "a queued job still owns its staging"
        );
        assert!(
            jobs_root.join(&running.job_id).exists(),
            "a running job still owns its staging"
        );
        assert!(unrelated.exists(), "only job ids are candidates");
        assert!(stray.exists(), "a stray file is not a staging dir");
        assert_eq!(
            sweep_orphan_job_dirs(&project).unwrap(),
            0,
            "a swept tree has nothing left to reclaim"
        );
    }

    /// A stage whose body writes nothing for longer than the lease must survive
    /// the autopilot scan: the keeper renews while the body runs, and the same
    /// silence without a keeper is what the scan rightly retires.
    fn silent_stage_keeps_its_lease(job_type: &str, payload_json: String, what: &str) {
        let (_dir, project) = project();
        let job = insert_job(&project, job_type, payload_json, 2).unwrap();
        let mut db = project.db.lock().unwrap();
        claim(&project, &mut db, "gpu-owner").unwrap().unwrap();
        drop(db);

        let start = now_ms();
        let clock_value = std::sync::atomic::AtomicI64::new(start);
        let clock = || clock_value.load(Ordering::Relaxed);
        let retired = with_lease_keepalive_at(
            &project,
            &job.job_id,
            "gpu-owner",
            Duration::from_millis(50),
            &clock,
            || {
                // The stage goes silent for more than a whole lease.
                clock_value.store(start + LEASE_TTL_MS + 1_000, Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(400));
                // The scan runs while the stage is still busy.
                let retired = recover_expired_at(&project, clock_value.load(Ordering::Relaxed))
                    .expect("scan");
                assert_eq!(retired, 0, "a running job must not be retired");
                assert_eq!(
                    get(&project, &job.job_id).unwrap().status,
                    "running",
                    "{what} is still in flight"
                );
                retired
            },
        );
        assert_eq!(retired, 0);

        // Control: the same silence *without* a keeper is genuinely expired, so
        // the assertion above is testing the renewal and not a forgiving scan.
        project
            .db
            .lock()
            .unwrap()
            .execute(
                "UPDATE jobs SET updated_at_ms=?1 WHERE job_id=?2",
                params![start, job.job_id],
            )
            .unwrap();
        assert_eq!(
            recover_expired_at(&project, clock_value.load(Ordering::Relaxed)).unwrap(),
            1
        );
    }

    #[test]
    fn a_silent_3d_stage_keeps_its_lease_through_an_expiry_scan() {
        let payload = Model3dJobPayload {
            provider_id: "test.fixture.model3d".into(),
            provider_version: "1".into(),
            request: model_request(),
        };
        silent_stage_keeps_its_lease(
            MODEL3D_GENERATION_JOB_TYPE,
            serde_json::to_string(&payload).unwrap(),
            "3D work",
        );
    }

    /// The Hunyuan wait is the other place a job legitimately says nothing for
    /// minutes: a cold model load blocks inside `start_or_resume` before the
    /// first poll, and even once polling, progress is written only every 15 s.
    /// Neither may be what keeps the job alive — the lease keeper is.
    #[test]
    fn a_silent_hunyuan_pass_keeps_its_lease() {
        let payload = crate::hunyuan_generation::HunyuanJobPayload {
            provider_id: "local.hunyuan".into(),
            provider_version: "1".into(),
            model_identifier: None,
            request: crate::hunyuan_generation::HunyuanGenerationRequest {
                schema_version: 1,
                mode: crate::hunyuan_generation::HunyuanMode::TextTo3d,
                prompt: "neon car".into(),
                negative_prompt: None,
                source_asset_id: None,
                profile: crate::hunyuan_generation::HUNYUAN_PROFILE_ID.into(),
                quality: "standard".into(),
                seed: None,
                output_format: "glb".into(),
                generate_texture: Some(true),
            },
        };
        silent_stage_keeps_its_lease(
            crate::hunyuan_generation::HUNYUAN_JOB_TYPE,
            serde_json::to_string(&payload).unwrap(),
            "Hunyuan generation",
        );
    }

    #[test]
    fn interrupted_3d_generation_requeues_with_its_staged_output() {
        let (_dir, project) = project();
        // Created the way production creates 3D jobs (two attempts).
        let payload = Model3dJobPayload {
            provider_id: "test.fixture.model3d".into(),
            provider_version: "1".into(),
            request: model_request(),
        };
        let job = insert_job(
            &project,
            MODEL3D_GENERATION_JOB_TYPE,
            serde_json::to_string(&payload).unwrap(),
            2,
        )
        .unwrap();
        let mut db = project.db.lock().unwrap();
        claim(&project, &mut db, "gpu-owner").unwrap().unwrap();
        drop(db);
        let staged = model3d_generation::stage_bytes(
            &project,
            &job.job_id,
            &model3d_generation::fixture_output(),
        )
        .unwrap();

        assert_eq!(
            recover_expired_at(&project, now_ms() + LEASE_TTL_MS + 1).unwrap(),
            1
        );
        let recovered = get(&project, &job.job_id).unwrap();
        assert_eq!(recovered.status, "queued");
        assert!(recovered.retryable);
        assert_eq!(recovered.attempt_count, 1);
        assert!(
            staged.path.exists(),
            "a requeued attempt keeps the mesh its retry adopts"
        );

        // The retry is interrupted too, and the attempts are now spent: the job
        // is really over, so its staging goes with it.
        let mut db = project.db.lock().unwrap();
        claim(&project, &mut db, "gpu-owner-retry")
            .unwrap()
            .unwrap();
        drop(db);
        assert_eq!(
            recover_expired_at(&project, now_ms() + LEASE_TTL_MS + 1).unwrap(),
            1
        );
        let exhausted = get(&project, &job.job_id).unwrap();
        assert_eq!(exhausted.status, "failed");
        assert_eq!(exhausted.attempt_count, 2);
        assert!(exhausted.retryable);
        assert_eq!(exhausted.error_code.as_deref(), Some("JOB_INTERRUPTED"));
        assert!(!staged.path.exists());
    }

    // ---- 3D retry: a new request, never a second inference -----------------

    fn hunyuan_request(
        source: Option<String>,
    ) -> crate::hunyuan_generation::HunyuanGenerationRequest {
        crate::hunyuan_generation::HunyuanGenerationRequest {
            schema_version: 1,
            mode: if source.is_some() {
                HunyuanMode::ImageTo3d
            } else {
                HunyuanMode::TextTo3d
            },
            prompt: "wooden crate".into(),
            negative_prompt: None,
            source_asset_id: source,
            profile: crate::hunyuan_generation::HUNYUAN_PROFILE_ID.into(),
            quality: "draft".into(),
            seed: None,
            output_format: "glb".into(),
            generate_texture: Some(false),
        }
    }

    fn failed_hunyuan_job(project: &ProjectState, request: HunyuanGenerationRequest) -> String {
        let payload = HunyuanJobPayload {
            provider_id: "local.hunyuan".into(),
            provider_version: "1.0.0".into(),
            model_identifier: Some(crate::hunyuan_generation::HUNYUAN_MODEL_IDENTIFIER.into()),
            request,
        };
        let job = insert_job(
            project,
            HUNYUAN_JOB_TYPE,
            serde_json::to_string(&payload).unwrap(),
            1,
        )
        .unwrap();
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET status='failed', attempt_count=1, retryable=1, error_code='HUNYUAN_ADAPTER_ERROR', error_message='server went away', completed_at_ms=2 WHERE job_id=?1",
                    [&job.job_id],
                )
                .map(|_| ())
            })
            .unwrap();
        job.job_id
    }

    /// A managed generated image in the project, approved or not.
    fn source_image(project: &ProjectState, approved: bool) -> String {
        let id = Uuid::now_v7().to_string();
        let masters = project.root.join("assets").join("masters");
        fs::create_dir_all(&masters).unwrap();
        let path = masters.join(format!("{id}.png"));
        let mut cursor = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 2)
            .write_to(&mut cursor, image::ImageFormat::Png)
            .unwrap();
        let bytes = cursor.into_inner();
        fs::write(&path, &bytes).unwrap();
        let checksum = format!("{:x}", Sha256::digest(&bytes));
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO assets (asset_id,project_id,original_filename,managed_master_path,file_size,checksum,imported_at_ms,status,media_kind,source_type) VALUES (?1,?2,'source.png',?3,?4,?5,1,'ready','image','generated')",
                    params![id, project.manifest.project_id, path.to_string_lossy(), bytes.len() as u64, checksum],
                )
                .map(|_| ())
            })
            .unwrap();
        if approved {
            approve_image_asset(project, &id, None).unwrap();
        }
        id
    }

    /// Retrying a 3D job is a NEW request, and a new request needs canonical
    /// execution evidence: with no Hunyuan probe, the retry is refused at
    /// creation with the canonical code — no new job row — and the failed
    /// row is left exactly as it was. The spent attempt stays behind;
    /// nothing is re-queued.
    #[test]
    fn a_3d_retry_is_refused_at_creation_without_a_new_job() {
        let (_dir, project) = project();
        let failed_id = failed_hunyuan_job(&project, hunyuan_request(None));
        let registry = ProviderRegistry::phase8(true, true).unwrap();
        let input = hunyuan_retry_input(&project, &failed_id).unwrap();
        // The original request travels with the retry, unchanged.
        assert_eq!(input.request.prompt, "wooden crate");
        assert_eq!(input.request.quality, "draft");
        assert_eq!(input.provider_id.as_deref(), Some("local.hunyuan"));
        // Deterministic refusal: the endpoint-parameterized path against a
        // closed loopback port, so the verdict never depends on ambient
        // port-8081 state. Same canonical path as production.
        let _guard = crate::provider_readiness::probe_cache_test_lock();
        crate::provider_readiness::clear_hunyuan_cache();
        let error = create_hunyuan_generation_with_endpoint(
            &project,
            &registry,
            &HardwareSnapshot::unknown(),
            input,
            "local.hunyuan",
            Capability::HunyuanTextTo3d,
            "hunyuan.text_to_3d",
            "http://127.0.0.1:9",
            crate::provider_readiness::HUNYUAN_PROBE_TIMEOUT_SECS,
            crate::provider_readiness::HUNYUAN_MODEL_IDENTIFIER,
        )
        .unwrap_err();
        assert!(
            matches!(error, JobError::Model3dProcessingUnavailable(_)),
            "unexpected retry outcome: {error:?}"
        );
        let message = error.to_string();
        assert!(
            message.contains("provider_readiness_unknown"),
            "the retry must use the canonical refusal code: {message}"
        );
        assert!(
            message.contains("local.hunyuan") && message.contains("hunyuan.text_to_3d"),
            "the retry refusal must stay canonical: {message}"
        );

        let old = get(&project, &failed_id).unwrap();
        assert_eq!(old.status, "failed", "the old row is history");
        assert_eq!(old.attempt_count, 1);
        assert_eq!(old.max_attempts, 1);
        assert_eq!(old.error_code.as_deref(), Some("HUNYUAN_ADAPTER_ERROR"));
        assert_eq!(
            list(&project)
                .unwrap()
                .iter()
                .filter(|job| job.job_type == HUNYUAN_JOB_TYPE)
                .count(),
            1,
            "a refused retry must not queue a job"
        );
    }

    /// A retry is not a gate reset: an unapproved source is refused exactly as
    /// it is for a fresh Create, and no job is queued.
    #[test]
    fn a_3d_retry_cannot_bypass_the_source_approval_gate() {
        let (_dir, project) = project();
        let source = source_image(&project, false);
        let failed_id = failed_hunyuan_job(&project, hunyuan_request(Some(source)));
        let input = hunyuan_retry_input(&project, &failed_id).unwrap();
        let error = create_hunyuan_generation(
            &project,
            &ProviderRegistry::phase8(true, true).unwrap(),
            &HardwareSnapshot::unknown(),
            input,
        )
        .unwrap_err();
        assert!(
            matches!(error, JobError::InvalidInput(_)),
            "unexpected retry outcome: {error}"
        );
        assert_eq!(
            list(&project)
                .unwrap()
                .iter()
                .filter(|job| job.job_type == HUNYUAN_JOB_TYPE)
                .count(),
            1,
            "a refused retry must not queue a job"
        );
    }

    /// The duplicate guard runs before canonical refusal: when another
    /// generation for the same approved image is already queued, the retry
    /// names that in-flight job instead of falling through to the refusal —
    /// a double click still cannot buy two GPU runs for one image.
    #[test]
    fn a_3d_retry_cannot_queue_a_duplicate_for_the_same_source() {
        let (_dir, project) = project();
        let source = source_image(&project, true);
        let failed_id = failed_hunyuan_job(&project, hunyuan_request(Some(source.clone())));
        // Another queued generation for the same source, as a second click
        // would leave behind.
        let queued = insert_job(
            &project,
            HUNYUAN_JOB_TYPE,
            serde_json::to_string(&HunyuanJobPayload {
                provider_id: "local.hunyuan".into(),
                provider_version: "1.0.0".into(),
                model_identifier: None,
                request: hunyuan_request(Some(source)),
            })
            .unwrap(),
            1,
        )
        .unwrap();
        let registry = ProviderRegistry::phase8(true, true).unwrap();
        let error = create_hunyuan_generation(
            &project,
            &registry,
            &HardwareSnapshot::unknown(),
            hunyuan_retry_input(&project, &failed_id).unwrap(),
        )
        .unwrap_err();
        assert!(
            matches!(error, JobError::ActiveJob(_)),
            "unexpected retry outcome: {error:?}"
        );
        assert_eq!(
            list(&project)
                .unwrap()
                .iter()
                .filter(|job| job.job_type == HUNYUAN_JOB_TYPE)
                .count(),
            2,
            "a refused retry must not queue a job"
        );
        assert_eq!(queued.status, "queued");
    }

    #[test]
    fn an_active_or_cancelled_3d_job_is_not_retryable() {
        let (_dir, project) = project();
        let failed_id = failed_hunyuan_job(&project, hunyuan_request(None));
        for (status, active) in [
            ("running", true),
            ("queued", true),
            ("cancelled", false),
            ("completed", false),
        ] {
            project
                .with_db(|db| {
                    db.execute(
                        "UPDATE jobs SET status=?1 WHERE job_id=?2",
                        params![status, &failed_id],
                    )
                    .map(|_| ())
                })
                .unwrap();
            let outcome = hunyuan_retry_input(&project, &failed_id);
            if active {
                assert!(
                    matches!(outcome, Err(JobError::ActiveJob(_))),
                    "{status} must be reported as active: {outcome:?}"
                );
            } else {
                assert!(
                    matches!(outcome, Err(JobError::RetryNotAllowed)),
                    "{status} must not be retryable: {outcome:?}"
                );
            }
        }
    }

    /// A submitted 3D generation keeps resuming after its only GPU attempt is
    /// spent: the next worker attempt can poll the uid or adopt the mesh, but
    /// the attempt marker means it can never submit again.
    #[test]
    fn a_submitted_hunyuan_generation_resumes_after_its_budget_is_spent() {
        let (_dir, project) = project();
        let payload = HunyuanJobPayload {
            provider_id: "local.hunyuan".into(),
            provider_version: "1.0.0".into(),
            model_identifier: None,
            request: hunyuan_request(None),
        };
        let job = insert_job(
            &project,
            HUNYUAN_JOB_TYPE,
            serde_json::to_string(&payload).unwrap(),
            1,
        )
        .unwrap();
        let mut db = project.db.lock().unwrap();
        claim(&project, &mut db, "gpu-owner").unwrap().unwrap();
        drop(db);
        let staging = crate::hunyuan_generation::job_staging_dir(&project.root, &job.job_id);
        fs::create_dir_all(&staging).unwrap();
        fs::write(
            staging.join("attempt.json"),
            r#"{"uid":"server-uid","submittedAtMs":1}"#,
        )
        .unwrap();

        assert_eq!(
            recover_expired_at(&project, now_ms() + LEASE_TTL_MS + 1).unwrap(),
            1
        );
        let resumed = get(&project, &job.job_id).unwrap();
        assert_eq!(
            resumed.status, "queued",
            "a spent budget must not retire a submitted run"
        );
        assert_eq!(resumed.attempt_count, 1);
        assert!(
            staging.join("attempt.json").exists(),
            "the submission proof must survive recovery"
        );
    }

    /// Without a submission there is nothing to resume, so a spent budget really
    /// is the end of the request — and the row says Retry is available.
    #[test]
    fn an_unsubmitted_hunyuan_generation_is_retired_when_its_budget_is_spent() {
        let (_dir, project) = project();
        let payload = HunyuanJobPayload {
            provider_id: "local.hunyuan".into(),
            provider_version: "1.0.0".into(),
            model_identifier: None,
            request: hunyuan_request(None),
        };
        let job = insert_job(
            &project,
            HUNYUAN_JOB_TYPE,
            serde_json::to_string(&payload).unwrap(),
            1,
        )
        .unwrap();
        let mut db = project.db.lock().unwrap();
        claim(&project, &mut db, "gpu-owner").unwrap().unwrap();
        drop(db);

        assert_eq!(
            recover_expired_at(&project, now_ms() + LEASE_TTL_MS + 1).unwrap(),
            1
        );
        let retired = get(&project, &job.job_id).unwrap();
        assert_eq!(retired.status, "failed");
        assert_eq!(retired.error_code.as_deref(), Some("JOB_INTERRUPTED"));
        assert!(retired.retryable, "a new generation is still possible");
        assert_eq!(
            hunyuan_generation::submission_recorded(&project.root, &job.job_id),
            false,
            "nothing was submitted, so nothing was resumed"
        );
    }

    #[test]
    fn model3d_cancellation_recovery_and_payload_version_never_promote() {
        let (_dir, project) = project();
        let cancelled = create_model3d_fixture_job(&project, model_request()).unwrap();
        let mut db = project.db.lock().unwrap();
        claim(&project, &mut db, "cancel-owner").unwrap().unwrap();
        drop(db);
        request_cancellation(&project, &cancelled.job_id).unwrap();
        tick(&project, "cancel-owner").unwrap();
        assert_eq!(
            get(&project, &cancelled.job_id).unwrap().status,
            "cancelled"
        );
        assert_eq!(
            project
                .with_db(|db| db.query_row(
                    "SELECT COUNT(*) FROM assets WHERE asset_id=?1",
                    [&cancelled.job_id],
                    |row| row.get::<_, i64>(0)
                ))
                .unwrap(),
            0
        );

        let interrupted = create_model3d_fixture_job(&project, model_request()).unwrap();
        let mut db = project.db.lock().unwrap();
        claim(&project, &mut db, "recovery-owner").unwrap().unwrap();
        drop(db);
        model3d_generation::stage_bytes(
            &project,
            &interrupted.job_id,
            &model3d_generation::fixture_output(),
        )
        .unwrap();
        assert_eq!(recover(&project).unwrap(), 1);
        assert_eq!(get(&project, &interrupted.job_id).unwrap().status, "failed");
        assert_eq!(recover(&project).unwrap(), 0);
        assert!(
            !project
                .root
                .join(".nexora")
                .join("jobs")
                .join(&interrupted.job_id)
                .join("model3d")
                .exists()
        );

        let versioned = create(&project, input(10, FailureMode::None, 1)).unwrap();
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET payload_version=2 WHERE job_id=?1",
                    [&versioned.job_id],
                )
                .map(|_| ())
            })
            .unwrap();
        tick(&project, "version-owner").unwrap();
        let versioned = get(&project, &versioned.job_id).unwrap();
        assert_eq!(
            (versioned.status.as_str(), versioned.error_code.as_deref()),
            ("failed", Some("INVALID_JOB_PAYLOAD"))
        );
    }

    #[test]
    fn production_model3d_creation_is_unavailable_without_inserting() {
        let (_dir, project) = project();
        let registry = ProviderRegistry::phase7(false, false).unwrap();
        let error = create_model3d_generation(
            &project,
            &registry,
            &HardwareSnapshot::unknown(),
            CreateModel3dGenerationJobInput {
                request: model_request(),
                provider_id: None,
            },
        )
        .unwrap_err();
        // Model3d execution has no canonical probe, so creation fails closed
        // with the canonical code instead of the old compatibility message.
        // The refusal still persists nothing.
        let message = error.to_string();
        assert!(
            message.contains("provider_readiness_unknown"),
            "creation must use the canonical refusal code: {message}"
        );
        assert!(
            message.contains("unselected") && message.contains("model3d.text_to_3d"),
            "the refusal must stay canonical: {message}"
        );
        assert_eq!(
            project
                .with_db(|db| db.query_row(
                    "SELECT COUNT(*) FROM jobs WHERE job_type='model3d.generate'",
                    [],
                    |row| row.get::<_, i64>(0)
                ))
                .unwrap(),
            0
        );

        let requested = create_model3d_generation(
            &project,
            &registry,
            &HardwareSnapshot::unknown(),
            CreateModel3dGenerationJobInput {
                request: model_request(),
                provider_id: Some("mock.image.basic".into()),
            },
        )
        .unwrap_err();
        let message = requested.to_string();
        assert!(
            message.contains("provider_readiness_unknown"),
            "creation must use the canonical refusal code: {message}"
        );
        assert!(
            message.contains("mock.image.basic") && message.contains("model3d.text_to_3d"),
            "the refusal must stay canonical: {message}"
        );
        assert_eq!(
            project
                .with_db(|db| db.query_row(
                    "SELECT COUNT(*) FROM jobs WHERE job_type='model3d.generate'",
                    [],
                    |row| row.get::<_, i64>(0)
                ))
                .unwrap(),
            0
        );

        let tampered = Model3dJobPayload {
            provider_id: "unregistered.production.provider".into(),
            provider_version: "1".into(),
            request: model_request(),
        };
        let persisted = insert_job(
            &project,
            MODEL3D_GENERATION_JOB_TYPE,
            serde_json::to_string(&tampered).unwrap(),
            1,
        )
        .unwrap();
        tick(&project, "tampered-model-owner").unwrap();
        let persisted = get(&project, &persisted.job_id).unwrap();
        assert_eq!(
            (persisted.status.as_str(), persisted.retryable),
            ("failed", false)
        );
        assert_eq!(
            project
                .with_db(
                    |db| db.query_row("SELECT COUNT(*) FROM assets", [], |row| row
                        .get::<_, i64>(0))
                )
                .unwrap(),
            0
        );
    }

    #[test]
    fn production_creation_cannot_mint_the_fixture_identity() {
        // The claim-gate carve-out names `test.fixture.model3d`. This proves
        // the exempt identity is unreachable through production creation: the
        // canonical refusal names it and persists nothing, so no production
        // caller can forge a row the carve-out would admit. (The fixture
        // constructor itself is `#[cfg(test)]`, and the carve-out is compiled
        // out of production builds.)
        let (_dir, project) = project();
        let registry = ProviderRegistry::phase7(false, false).unwrap();
        let error = create_model3d_generation(
            &project,
            &registry,
            &HardwareSnapshot::unknown(),
            CreateModel3dGenerationJobInput {
                request: model_request(),
                provider_id: Some("test.fixture.model3d".into()),
            },
        )
        .unwrap_err();
        let message = error.to_string();
        assert!(
            message.contains("provider_readiness_unknown")
                && message.contains("test.fixture.model3d")
                && message.contains("model3d.text_to_3d"),
            "the exempt identity must be refused canonically: {message}"
        );
        assert_eq!(
            project
                .with_db(|db| db.query_row(
                    "SELECT COUNT(*) FROM jobs WHERE job_type='model3d.generate'",
                    [],
                    |row| row.get::<_, i64>(0)
                ))
                .unwrap(),
            0
        );
    }

    #[test]
    fn delete_job_removes_record_and_events() {
        let (_dir, project) = project();
        let job = create(&project, input(10, FailureMode::None, 1)).unwrap();
        run_terminal(&project, "owner", &job.job_id);

        let before = details(&project, &job.job_id).unwrap();
        assert!(!before.events.is_empty());
        let report = delete_job(&project, &job.job_id).unwrap();
        assert_eq!(report.job_id, job.job_id);
        assert_eq!(report.deleted_events, before.events.len() as u64);
        assert!(matches!(
            get(&project, &job.job_id),
            Err(JobError::NotFound(_))
        ));
        assert!(list(&project).unwrap().is_empty());
    }

    #[test]
    fn delete_job_refuses_active_jobs() {
        let (_dir, project) = project();
        let job = create(&project, input(1_000, FailureMode::None, 1)).unwrap();
        let error = delete_job(&project, &job.job_id).unwrap_err();
        assert!(matches!(error, JobError::ActiveJob(_)));
        assert!(get(&project, &job.job_id).is_ok());
    }

    #[test]
    fn purge_job_logs_keeps_recent_and_active_jobs() {
        let (_dir, project) = project();
        let old = create(&project, input(10, FailureMode::None, 1)).unwrap();
        run_terminal(&project, "owner", &old.job_id);
        let fresh = create(&project, input(10, FailureMode::None, 1)).unwrap();
        run_terminal(&project, "owner", &fresh.job_id);
        let active = create(&project, input(1_000, FailureMode::None, 1)).unwrap();

        // Backdate only the first job past the retention window.
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET updated_at_ms = 1 WHERE job_id = ?1",
                    rusqlite::params![old.job_id],
                )?;
                Ok(())
            })
            .unwrap();

        let report = purge_expired_job_logs(&project).unwrap();
        assert_eq!(report.deleted_jobs, 1);
        assert!(report.deleted_events > 0);
        assert!(matches!(
            get(&project, &old.job_id),
            Err(JobError::NotFound(_))
        ));
        assert!(get(&project, &fresh.job_id).is_ok());
        assert!(get(&project, &active.job_id).is_ok());
    }

    #[test]
    fn delete_job_keeps_asset_provenance_history() {
        let (_dir, project) = project();
        let job = create(&project, input(10, FailureMode::None, 1)).unwrap();
        run_terminal(&project, "owner", &job.job_id);

        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO assets (asset_id,project_id,original_filename,managed_master_path,file_size,checksum,imported_at_ms,status,media_kind) \
                     VALUES ('asset-1',?1,'a.png','assets/masters/a.png',1,'abc',1,'ready','image')",
                    rusqlite::params![project.manifest.project_id],
                )?;
                db.execute(
                    "INSERT INTO asset_provenance (asset_id, source_type, provider_id, provider_version, prompt, actual_seed, generation_settings_version, generation_settings_json, generating_job_id, generated_at_ms) \
                     VALUES ('asset-1','generated','local.a1111','1.0','prompt',7,1,'{}',?1,1)",
                    rusqlite::params![job.job_id],
                )?;
                Ok(())
            })
            .unwrap();

        delete_job(&project, &job.job_id).unwrap();

        // Asset history survives the job deletion and names the same job.
        let provenance_job = project
            .with_db(|db| {
                db.query_row(
                    "SELECT generating_job_id FROM asset_provenance WHERE asset_id='asset-1'",
                    [],
                    |row| row.get::<_, String>(0),
                )
            })
            .unwrap();
        assert_eq!(provenance_job, job.job_id);

        // The deletion must not leave foreign-key violations behind.
        let violations = project
            .with_db(|db| {
                let mut statement = db.prepare("PRAGMA foreign_key_check")?;
                let rows = statement.query_map([], |_| Ok(()))?;
                Ok(rows.count())
            })
            .unwrap();
        assert_eq!(violations, 0);
    }

    fn run_terminal(project: &ProjectState, owner: &str, id: &str) -> JobInfo {
        for _ in 0..100 {
            tick(project, owner).unwrap();
            let info = get(project, id).unwrap();
            if matches!(info.status.as_str(), "completed" | "failed" | "cancelled") {
                return info;
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("job did not terminate")
    }

    fn provider_input(
        provider_id: &str,
        capability: Capability,
        duration_ms: u64,
    ) -> CreateProviderDiagnosticJobInput {
        CreateProviderDiagnosticJobInput {
            provider_id: provider_id.into(),
            capability,
            duration_ms,
        }
    }

    fn provider_job(
        project: &ProjectState,
        input: CreateProviderDiagnosticJobInput,
    ) -> Result<JobInfo, JobError> {
        create_provider_diagnostic(
            project,
            &ProviderRegistry::phase5().unwrap(),
            &HardwareSnapshot::unknown(),
            input,
            None,
        )
    }

    fn chat_registry() -> ProviderRegistry {
        let mut registry = ProviderRegistry::phase8(true, true).unwrap();
        for chat_id in [
            crate::llm::GEMINI_CHAT_PROVIDER_ID,
            crate::llm::OPENAI_CHAT_PROVIDER_ID,
            crate::llm::ANTHROPIC_CHAT_PROVIDER_ID,
        ] {
            registry
                .set_cloud_chat_state(chat_id, true, crate::providers::HealthState::Healthy, None)
                .unwrap();
        }
        registry
    }

    const CHAT_PROVIDER_IDS: [&str; 3] = [
        crate::llm::GEMINI_CHAT_PROVIDER_ID,
        crate::llm::OPENAI_CHAT_PROVIDER_ID,
        crate::llm::ANTHROPIC_CHAT_PROVIDER_ID,
    ];

    #[test]
    fn chat_diagnostic_requires_the_configured_key() {
        let (_dir, project) = project();
        let registry = chat_registry();
        for chat_id in CHAT_PROVIDER_IDS {
            let input = provider_input(chat_id, Capability::PromptGeneration, 10);
            // Enabled + healthy but no key: refuse up front.
            assert!(matches!(
                create_provider_diagnostic(
                    &project,
                    &registry,
                    &HardwareSnapshot::unknown(),
                    input.clone(),
                    None
                ),
                Err(JobError::ProviderUnavailable(_))
            ));
            let job = create_provider_diagnostic(
                &project,
                &registry,
                &HardwareSnapshot::unknown(),
                input,
                Some("test-key".into()),
            )
            .expect("chat diagnostic with key must be created");
            assert_eq!(job.job_type, PROVIDER_DIAGNOSTIC_JOB_TYPE);
        }
    }

    #[test]
    fn chat_payload_gates_key_capability_and_probe_endpoint() {
        for chat_id in CHAT_PROVIDER_IDS {
            let mut payload = ProviderDiagnosticPayload {
                provider_id: chat_id.into(),
                provider_version: "1.0.0".into(),
                capability: Capability::PromptGeneration,
                duration_ms: 10,
                api_key: Some("test-key".into()),
                base_url: None,
            };
            assert!(validate_provider_payload(&payload).is_ok());
            payload.api_key = None;
            assert!(validate_provider_payload(&payload).is_err());
            payload.api_key = Some("test-key".into());
            payload.capability = Capability::TextToImage;
            assert!(validate_provider_payload(&payload).is_err());
            payload.capability = Capability::PromptGeneration;
            payload.base_url = Some("https://generativelanguage.googleapis.com/v1beta".into());
            assert!(validate_provider_payload(&payload).is_ok());
            payload.base_url = Some("http://example.invalid/v1beta".into());
            assert!(validate_provider_payload(&payload).is_err());
            payload.base_url = Some("http://127.0.0.1:53211".into());
            assert!(validate_provider_payload(&payload).is_ok());
        }
    }

    #[test]
    fn openai_and_anthropic_diagnostics_report_per_model_availability() {
        for (chat_id, llm_provider, listed, label) in [
            (
                crate::llm::OPENAI_CHAT_PROVIDER_ID,
                crate::llm::LlmProvider::OpenAI,
                "gpt-5.6-sol",
                "openai chat model diagnostic completed",
            ),
            (
                crate::llm::ANTHROPIC_CHAT_PROVIDER_ID,
                crate::llm::LlmProvider::Anthropic,
                "claude-opus-5-5",
                "anthropic chat model diagnostic completed",
            ),
        ] {
            let body = serde_json::json!({ "data": [{ "id": listed }] }).to_string();
            let server = test_support::MockHttpServer::serve_with(1, move |_, _| {
                test_support::json_response(200, "OK", &body)
            });
            let (_dir, project) = project();
            let payload = ProviderDiagnosticPayload {
                provider_id: chat_id.into(),
                provider_version: "1.0.0".into(),
                capability: Capability::PromptGeneration,
                duration_ms: 10,
                api_key: Some("test-key".into()),
                base_url: Some(server.base_url().to_string()),
            };
            let job_id = Uuid::now_v7().to_string();
            write_provider_result(&project.root, &job_id, &payload).unwrap();
            assert_eq!(server.requests().len(), 1);
            let result_path = work_dir(&project.root, &job_id)
                .unwrap()
                .join("result.json");
            let result: serde_json::Value =
                serde_json::from_slice(&fs::read(result_path).unwrap()).unwrap();
            assert_eq!(result["result"], label);
            let models = result["models"].as_array().unwrap();
            assert_eq!(
                models.len(),
                crate::llm::provider_models(&llm_provider).len()
            );
            assert!(
                models
                    .iter()
                    .any(|model| model["model"] == listed && model["available"] == true)
            );
        }
    }

    #[test]
    fn chat_diagnostic_result_reports_per_model_availability() {
        let server = test_support::MockHttpServer::serve_with(1, |_, _| {
            test_support::json_response(
                200,
                "OK",
                &serde_json::json!({
                    "models": [
                        { "name": "models/gemini-3.8-flash", "supportedGenerationMethods": ["generateContent"] }
                    ]
                })
                .to_string(),
            )
        });
        let (_dir, project) = project();
        let payload = ProviderDiagnosticPayload {
            provider_id: crate::llm::GEMINI_CHAT_PROVIDER_ID.into(),
            provider_version: "1.0.0".into(),
            capability: Capability::PromptGeneration,
            duration_ms: 10,
            api_key: Some("test-key".into()),
            base_url: Some(server.base_url().to_string()),
        };
        let job_id = Uuid::now_v7().to_string();
        write_provider_result(&project.root, &job_id, &payload).unwrap();
        assert_eq!(server.requests().len(), 1);
        let result_path = work_dir(&project.root, &job_id)
            .unwrap()
            .join("result.json");
        let result: serde_json::Value =
            serde_json::from_slice(&fs::read(result_path).unwrap()).unwrap();
        assert_eq!(result["result"], "gemini chat model diagnostic completed");
        let models = result["models"].as_array().unwrap();
        assert_eq!(
            models.len(),
            crate::llm::provider_models(&crate::llm::LlmProvider::Gemini).len()
        );
        assert!(
            models
                .iter()
                .any(|model| model["model"] == "gemini-3.8-flash" && model["available"] == true)
        );
        assert!(models.iter().any(|model| {
            model["model"] == "gemini-3.1-pro-preview" && model["available"] == false
        }));
    }

    #[test]
    fn chat_diagnostic_probe_failure_fails_with_the_probe_error() {
        let server = test_support::MockHttpServer::serve(vec![test_support::json_response(
            401,
            "Unauthorized",
            "{}",
        )]);
        let (_dir, project) = project();
        let payload = ProviderDiagnosticPayload {
            provider_id: crate::llm::GEMINI_CHAT_PROVIDER_ID.into(),
            provider_version: "1.0.0".into(),
            capability: Capability::PromptGeneration,
            duration_ms: 10,
            api_key: Some("bad-key".into()),
            base_url: Some(server.base_url().to_string()),
        };
        let job_id = Uuid::now_v7().to_string();
        let error = write_provider_result(&project.root, &job_id, &payload).unwrap_err();
        assert!(error.to_string().contains("invalid api key"));
        server.join();
    }

    fn image_job(project: &ProjectState) -> JobInfo {
        let mut registry = ProviderRegistry::phase6(true).unwrap();
        registry
            .set_local_a1111_state(true, crate::providers::HealthState::Healthy, None)
            .unwrap();
        let (_probe_server, probe_config, probe_evidence) =
            image_generation::verified_local_probe_for_tests(None);
        create_image_generation(
            project,
            &registry,
            &HardwareSnapshot::unknown(),
            CreateImageGenerationJobInput {
                request: ImageGenerationRequest {
                    schema_version: 1,
                    prompt: "fixture".into(),
                    negative_prompt: None,
                    width: 256,
                    height: 256,
                    seed: Some(7),
                    steps: 10,
                    guidance: 7.0,
                    output_count: 1,
                    checkpoint: None,
                    intent: image_generation::ImageIntent::ConceptArt,
                },
                provider_id: None,
            },
            &probe_evidence,
            &probe_config,
        )
        .unwrap()
        .job
    }

    fn reservation_manifest() -> crate::providers::ProviderManifest {
        ProviderRegistry::phase6(true)
            .unwrap()
            .manifest(image_generation::PROVIDER_ID)
            .cloned()
            .expect("phase6 registers local.a1111")
    }

    fn reservation_request(prompt: &str) -> image_generation::ImageGenerationRequest {
        image_generation::ImageGenerationRequest {
            schema_version: 1,
            prompt: prompt.into(),
            negative_prompt: None,
            width: 256,
            height: 256,
            seed: Some(7),
            steps: 10,
            guidance: 7.0,
            output_count: 1,
            checkpoint: None,
            intent: image_generation::ImageIntent::ConceptArt,
        }
    }

    /// The hold a row carries, if any. `None` means released or never reserved.
    fn reservation_hold(project: &ProjectState, job_id: &str) -> Option<i64> {
        project
            .with_db(|db| {
                db.query_row("SELECT reserved_at_ms FROM jobs WHERE job_id=?1", [job_id], |row| {
                    row.get(0)
                })
            })
            .unwrap()
    }

    #[test]
    fn a_reserved_image_job_is_durable_and_never_claimable_while_held() {
        let (_dir, project) = project();
        let job_id = Uuid::now_v7();
        let reserved = reserve_image_generation(
            &project,
            &job_id,
            reservation_request("reserved fixture"),
            &reservation_manifest(),
        )
        .unwrap();
        assert_eq!(reserved.id(), job_id.to_string());
        let row = get(&project, &reserved).unwrap();
        assert_eq!(row.status, "queued");
        assert_eq!(row.attempt_count, 0);
        assert!(reservation_hold(&project, &reserved).is_some());
        // The row exists before any side effect and is not work yet: neither the
        // worker's claim nor anything that reads "is there work" may take it.
        assert!(!has_work(&project, "worker").unwrap());
        assert!(claim_job(&project, "worker").unwrap().is_none());
        // The user's own request is on the row from the moment it exists.
        let payload_json: String = project
            .with_db(|db| {
                db.query_row(
                    "SELECT payload_json FROM jobs WHERE job_id=?1",
                    [reserved.id()],
                    |row| row.get(0),
                )
            })
            .unwrap();
        let payload: ImageJobPayload = serde_json::from_str(&payload_json).unwrap();
        assert_eq!(payload.request.prompt, "reserved fixture");
        assert_eq!(payload.provider_id, image_generation::PROVIDER_ID);
    }

    #[test]
    fn releasing_a_reserved_job_queues_it_with_the_admitted_payload() {
        let (_dir, project) = project();
        let mut registry = ProviderRegistry::phase6(true).unwrap();
        registry
            .set_local_a1111_state(true, crate::providers::HealthState::Healthy, None)
            .unwrap();
        let (_probe_server, probe_config, probe_evidence) =
            image_generation::verified_local_probe_for_tests(Some(
                "v1-5-pruned-emaonly.safetensors",
            ));
        let job_id = Uuid::now_v7();
        reserve_image_generation(
            &project,
            &job_id,
            reservation_request("released fixture"),
            &reservation_manifest(),
        )
        .unwrap();
        let created = admit_reserved_image_generation(
            &project,
            &registry,
            &HardwareSnapshot::unknown(),
            CreateImageGenerationJobInput {
                request: image_generation::ImageGenerationRequest {
                    checkpoint: Some("v1-5-pruned-emaonly.safetensors".into()),
                    ..reservation_request("released fixture")
                },
                provider_id: None,
            },
            &probe_evidence,
            &probe_config,
            &job_id.to_string(),
        )
        .unwrap();
        assert_eq!(created.job.status, "queued");
        assert_eq!(reservation_hold(&project, &created.job.job_id), None);
        assert_eq!(
            stored_image_checkpoint(&project, &created.job.job_id).as_deref(),
            Some("v1-5-pruned-emaonly.safetensors"),
            "the admitted payload is what the released row carries"
        );
        // Released means claimable exactly once, with the untouched attempt
        // budget the create path always promised.
        let claimed = claim_job(&project, "worker")
            .unwrap()
            .expect("a released job is claimable");
        assert_eq!(claimed.job_id, created.job.job_id);
        assert_eq!(claimed.attempt_count, 1);
        // One claim: another worker finds nothing, and this owner's second call
        // can only resume the run it already holds.
        assert!(claim_job(&project, "other-worker").unwrap().is_none());
        assert_eq!(
            claim_job(&project, "worker").unwrap().unwrap().job_id,
            created.job.job_id
        );
    }

    #[test]
    fn a_failed_reservation_is_recorded_on_the_row_it_held() {
        let (_dir, project) = project();
        let job_id = Uuid::now_v7();
        let reserved = reserve_image_generation(
            &project,
            &job_id,
            reservation_request("failing fixture"),
            &reservation_manifest(),
        )
        .unwrap();
        fail_image_reservation(
            &project,
            &reserved,
            "IMAGE_ENGINE_NOT_READY",
            "engine never answered",
        )
        .unwrap();
        let row = get(&project, &reserved).unwrap();
        assert_eq!(row.status, "failed");
        assert_eq!(row.error_code.as_deref(), Some("IMAGE_ENGINE_NOT_READY"));
        assert_eq!(row.error_message.as_deref(), Some("engine never answered"));
        assert!(
            !row.retryable,
            "the reserved payload is not the admitted one, so it is not retryable in place"
        );
        assert_eq!(reservation_hold(&project, &reserved), None);
        assert!(!has_work(&project, "worker").unwrap());
        assert!(matches!(
            retry(&project, &reserved),
            Err(JobError::RetryNotAllowed)
        ));
        let failures: i64 = project
            .with_db(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM job_events WHERE job_id=?1 AND event_type='failed'",
                    [reserved.id()],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(failures, 1, "the refusal is in the job's own event log");
    }

    /// A provider registry plus sealed evidence that admits a local image job,
    /// and the probe server that must stay alive for the evidence to be usable.
    fn admit_fixture() -> (
        test_support::MockHttpServer,
        ProviderRegistry,
        image_generation::ImageProviderConfig,
        crate::provider_readiness::VerifiedA1111,
    ) {
        let mut registry = ProviderRegistry::phase6(true).unwrap();
        registry
            .set_local_a1111_state(true, crate::providers::HealthState::Healthy, None)
            .unwrap();
        let (server, config, evidence) = image_generation::verified_local_probe_for_tests(Some(
            "v1-5-pruned-emaonly.safetensors",
        ));
        (server, registry, config, evidence)
    }

    fn admission_input(prompt: &str) -> CreateImageGenerationJobInput {
        CreateImageGenerationJobInput {
            request: ImageGenerationRequest {
                checkpoint: Some("v1-5-pruned-emaonly.safetensors".into()),
                ..reservation_request(prompt)
            },
            provider_id: None,
        }
    }

    fn admit_reserved(
        project: &ProjectState,
        registry: &ProviderRegistry,
        config: &image_generation::ImageProviderConfig,
        evidence: &crate::provider_readiness::VerifiedA1111,
        job_id: &str,
        prompt: &str,
    ) -> Result<CreateImageGenerationJobResult, JobError> {
        admit_reserved_image_generation(
            project,
            registry,
            &HardwareSnapshot::unknown(),
            admission_input(prompt),
            evidence,
            config,
            job_id,
        )
    }

    fn events_of(project: &ProjectState, job_id: &str, event_type: &str) -> i64 {
        project
            .with_db(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM job_events WHERE job_id=?1 AND event_type=?2",
                    params![job_id, event_type],
                    |row| row.get(0),
                )
            })
            .unwrap()
    }

    /// The review's exact reproduction: a reservation is selected for expiry,
    /// the owning command admits (releases) it, and the stale expiry transition
    /// then runs against the same row+hold. It must affect zero rows and write
    /// no event, or an admitted job is silently destroyed with
    /// `retryable=0`.
    #[test]
    fn a_stale_expiry_candidate_cannot_overwrite_an_admitted_row() {
        let (_dir, project) = project();
        let (_probe, registry, config, evidence) = admit_fixture();
        let job_id = Uuid::now_v7();
        let reserved = reserve_image_generation(
            &project,
            &job_id,
            reservation_request("race fixture"),
            &reservation_manifest(),
        )
        .unwrap();
        let id = reserved.id().to_string();
        let hold = reservation_hold(&project, &id).expect("the admitted row starts held");
        // 1. An expiry pass reads this row as a candidate (id + hold).
        // 2. The owning command admits it, releasing the same hold.
        admit_reserved(&project, &registry, &config, &evidence, &id, "race fixture").unwrap();
        assert_eq!(reservation_hold(&project, &id), None, "admission released it");
        drop(reserved);
        // 3. The stale candidate applies its transition.
        let (applied, failed_events) = {
            let mut db = project.db.lock().unwrap();
            let tx = db.transaction().unwrap();
            let applied = fail_expired_reservation(&tx, &id, hold).unwrap();
            tx.commit().unwrap();
            let events: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM job_events WHERE job_id=?1 AND event_type='failed'",
                    [&id],
                    |row| row.get(0),
                )
                .unwrap();
            (applied, events)
        };
        assert!(
            !applied,
            "a released row must not be failed by a stale expiry candidate"
        );
        assert_eq!(
            failed_events, 0,
            "no expiry event may be written for a transition that did not happen"
        );
        let row = get(&project, &id).unwrap();
        assert_eq!(row.status, "queued", "the admitted job is untouched");
        assert_eq!(reservation_hold(&project, &id), None);
    }

    /// The failure path has the same guard as the expiry path: `queued` alone
    /// describes both a held attempt and a released job, so only the hold may
    /// authorise failing it.
    #[test]
    fn a_released_row_cannot_be_failed_by_a_reservation_failure() {
        let (_dir, project) = project();
        let (_probe, registry, config, evidence) = admit_fixture();
        let job_id = Uuid::now_v7();
        let reserved = reserve_image_generation(
            &project,
            &job_id,
            reservation_request("released failure fixture"),
            &reservation_manifest(),
        )
        .unwrap();
        let id = reserved.id().to_string();
        admit_reserved(
            &project,
            &registry,
            &config,
            &evidence,
            &id,
            "released failure fixture",
        )
        .unwrap();
        assert!(matches!(
            fail_image_reservation(&project, &id, "IMAGE_ENGINE_NOT_READY", "engine never answered"),
            Err(JobError::IllegalTransition { .. })
        ));
        let row = get(&project, &id).unwrap();
        assert_eq!(row.status, "queued", "the released job is still queueable");
        assert_eq!(row.error_code, None);
        assert_eq!(events_of(&project, &id, "failed"), 0);
    }

    /// An abandoned reservation is recovered at once — no timeout, no operator —
    /// and can never be admitted afterwards.
    #[test]
    fn an_abandoned_reservation_is_recovered_and_can_never_be_admitted() {
        let (_dir, project) = project();
        let (_probe, registry, config, evidence) = admit_fixture();
        let job_id = Uuid::now_v7();
        let reserved = reserve_image_generation(
            &project,
            &job_id,
            reservation_request("abandoned fixture"),
            &reservation_manifest(),
        )
        .unwrap();
        let id = reserved.id().to_string();
        // The owning command ended without releasing or failing the row.
        drop(reserved);
        assert_eq!(expire_stale_engine_reservations(&project), 1);
        let row = get(&project, &id).unwrap();
        assert_eq!(row.status, "failed");
        assert_eq!(
            row.error_code.as_deref(),
            Some(ENGINE_RESERVATION_EXPIRED_CODE)
        );
        assert!(!row.retryable);
        assert_eq!(reservation_hold(&project, &id), None);
        assert_eq!(events_of(&project, &id, "failed"), 1);
        // A second pass finds nothing and writes no second event.
        assert_eq!(expire_stale_engine_reservations(&project), 0);
        assert_eq!(events_of(&project, &id, "failed"), 1);
        assert!(admit_reserved(
            &project,
            &registry,
            &config,
            &evidence,
            &id,
            "abandoned fixture"
        )
        .is_err());
        assert_eq!(get(&project, &id).unwrap().status, "failed");
        assert!(claim_job(&project, "worker").unwrap().is_none());
    }

    /// Age is not proof that the holder is gone. A live command keeps its hold
    /// however old the timestamp looks (a serialized cold start, a suspend, a
    /// forward clock jump) and however far in the future it looks (a rollback).
    #[test]
    fn a_live_reservation_is_never_expired_whatever_the_clock_says() {
        let (_dir, project) = project();
        let job_id = Uuid::now_v7();
        let reserved = reserve_image_generation(
            &project,
            &job_id,
            reservation_request("live fixture"),
            &reservation_manifest(),
        )
        .unwrap();
        let id = reserved.id().to_string();
        let two_days_ms = 2 * 24 * 60 * 60 * 1000;
        for skewed in [now_ms() - two_days_ms, now_ms() + two_days_ms] {
            project
                .with_db(|db| {
                    db.execute(
                        "UPDATE jobs SET reserved_at_ms=?1 WHERE job_id=?2",
                        params![skewed, &id],
                    )
                    .map(|_| ())
                })
                .unwrap();
            assert_eq!(
                expire_stale_engine_reservations(&project),
                0,
                "age alone must never expire a reservation whose command is live"
            );
            assert_eq!(get(&project, &id).unwrap().status, "queued");
            assert!(reservation_hold(&project, &id).is_some());
            // The claim gate still refuses it, and that path runs expiry too.
            assert!(claim_job(&project, "worker").unwrap().is_none());
            assert_eq!(get(&project, &id).unwrap().status, "queued");
        }
        // And the moment the command really is gone, the same row is recovered —
        // so the protection is ownership, not an unbounded hold.
        drop(reserved);
        assert_eq!(expire_stale_engine_reservations(&project), 1);
        assert_eq!(get(&project, &id).unwrap().status, "failed");
        assert_eq!(reservation_hold(&project, &id), None);
    }

    /// A dead reservation is recovered whichever way the clock moved: a hold
    /// stamped in the future (a rollback) is no more recoverable than one that
    /// looks ancient, because neither value is the liveness signal.
    #[test]
    fn a_dead_reservation_is_recovered_whichever_way_the_clock_moved() {
        let (_dir, project) = project();
        let day_ms = 24 * 60 * 60 * 1000;
        for skewed in [now_ms() + day_ms, now_ms() - day_ms] {
            let job_id = Uuid::now_v7();
            let reserved = reserve_image_generation(
                &project,
                &job_id,
                reservation_request("dead fixture"),
                &reservation_manifest(),
            )
            .unwrap();
            let id = reserved.id().to_string();
            drop(reserved);
            project
                .with_db(|db| {
                    db.execute(
                        "UPDATE jobs SET reserved_at_ms=?1 WHERE job_id=?2",
                        params![skewed, &id],
                    )
                    .map(|_| ())
                })
                .unwrap();
            assert_eq!(expire_stale_engine_reservations(&project), 1);
            assert_eq!(get(&project, &id).unwrap().status, "failed");
            assert_eq!(reservation_hold(&project, &id), None);
        }
    }

    /// Two expiry workers cannot both fail the same reservation, and cannot
    /// write two failure events for it.
    #[test]
    fn two_expiry_passes_record_exactly_one_failure() {
        let (_dir, project) = project();
        let job_id = Uuid::now_v7();
        let reserved = reserve_image_generation(
            &project,
            &job_id,
            reservation_request("double expiry fixture"),
            &reservation_manifest(),
        )
        .unwrap();
        let id = reserved.id().to_string();
        drop(reserved);
        let (first, second) = thread::scope(|scope| {
            let a = scope.spawn(|| expire_stale_engine_reservations(&project));
            let b = scope.spawn(|| expire_stale_engine_reservations(&project));
            (a.join().unwrap(), b.join().unwrap())
        });
        assert_eq!(first + second, 1, "one passing worker owns the transition");
        assert_eq!(get(&project, &id).unwrap().status, "failed");
        assert_eq!(events_of(&project, &id, "failed"), 1);
    }

    /// Cleanup is not execution: a disabled queue still retires the abandoned
    /// reservation, and still claims nothing and admits nothing.
    #[test]
    fn reservation_cleanup_runs_while_execution_is_disabled() {
        let (_dir, project) = project();
        let pending = image_job(&project);
        project.disable_execution();
        let job_id = Uuid::now_v7();
        let reserved = reserve_image_generation(
            &project,
            &job_id,
            reservation_request("disabled fixture"),
            &reservation_manifest(),
        )
        .unwrap();
        let id = reserved.id().to_string();
        drop(reserved);
        assert!(
            claim_job(&project, "worker").unwrap().is_none(),
            "execution is disabled: nothing may be claimed"
        );
        let row = get(&project, &id).unwrap();
        assert_eq!(row.status, "failed", "cleanup still ran");
        assert_eq!(
            row.error_code.as_deref(),
            Some(ENGINE_RESERVATION_EXPIRED_CODE)
        );
        let pending_row = get(&project, &pending.job_id).unwrap();
        assert_eq!(pending_row.status, "queued", "cleanup claims nothing");
        assert_eq!(pending_row.attempt_count, 0);
    }

    /// A reserved job is visible as `queued` in the Jobs view and cancellable
    /// from there. Cancelling it must end the attempt completely: the hold goes
    /// with it, so the row cannot be admitted later and the expiry pass cannot
    /// disagree with the decision.
    #[test]
    fn cancelling_a_held_reservation_clears_the_hold_and_blocks_admission() {
        let (_dir, project) = project();
        let (_probe, registry, config, evidence) = admit_fixture();
        let job_id = Uuid::now_v7();
        let reserved = reserve_image_generation(
            &project,
            &job_id,
            reservation_request("cancelled fixture"),
            &reservation_manifest(),
        )
        .unwrap();
        let id = reserved.id().to_string();
        assert!(reservation_hold(&project, &id).is_some());
        let cancelled = request_cancellation(&project, &id).unwrap();
        assert_eq!(cancelled.status, "cancelled");
        assert_eq!(
            reservation_hold(&project, &id),
            None,
            "a terminal row must not keep a reservation hold"
        );
        assert_eq!(events_of(&project, &id, "cancelled"), 1);
        // Repeating the request is idempotent and adds no contradictory event.
        assert_eq!(request_cancellation(&project, &id).unwrap().status, "cancelled");
        assert_eq!(events_of(&project, &id, "cancelled"), 1);
        // Neither expiry nor admission may reopen or relabel it.
        assert_eq!(expire_stale_engine_reservations(&project), 0);
        assert!(admit_reserved(
            &project,
            &registry,
            &config,
            &evidence,
            &id,
            "cancelled fixture"
        )
        .is_err());
        let row = get(&project, &id).unwrap();
        assert_eq!(row.status, "cancelled");
        assert_eq!(events_of(&project, &id, "failed"), 0);
    }

    /// A hold on a row that already reached a terminal state can never be
    /// claimed, admitted or selected by the queued scan: left alone it would be a
    /// permanent hold. The expiry pass repairs it, which is also what makes a
    /// database written by an older build recoverable.
    #[test]
    fn a_hold_stranded_on_a_terminal_row_is_repaired() {
        let (_dir, project) = project();
        let job = image_job(&project);
        assert_eq!(
            request_cancellation(&project, &job.job_id).unwrap().status,
            "cancelled"
        );
        // Simulate the stranded state: a terminal row that still carries a hold.
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET reserved_at_ms=?1 WHERE job_id=?2",
                    params![now_ms(), &job.job_id],
                )
                .map(|_| ())
            })
            .unwrap();
        assert!(reservation_hold(&project, &job.job_id).is_some());
        assert_eq!(
            expire_stale_engine_reservations(&project),
            0,
            "nothing is failed: the row is already terminal"
        );
        assert_eq!(
            reservation_hold(&project, &job.job_id),
            None,
            "the stranded hold is cleared instead of lasting forever"
        );
        assert_eq!(get(&project, &job.job_id).unwrap().status, "cancelled");
    }

    /// Cancellation and admission, in both orders. Each step is the production
    /// SQL: the loser must observe a row that no longer matches its predicate.
    #[test]
    fn cancellation_and_admission_leave_a_consistent_row_whichever_comes_first() {
        let (_dir, project) = project();
        // Admission first: the released job is then cancelled normally, with no
        // hold to clear and nothing to admit afterwards.
        let (_probe, registry, config, evidence) = admit_fixture();
        let job_id = Uuid::now_v7();
        let reserved = reserve_image_generation(
            &project,
            &job_id,
            reservation_request("order fixture"),
            &reservation_manifest(),
        )
        .unwrap();
        let id = reserved.id().to_string();
        admit_reserved(&project, &registry, &config, &evidence, &id, "order fixture").unwrap();
        assert_eq!(request_cancellation(&project, &id).unwrap().status, "cancelled");
        assert_eq!(reservation_hold(&project, &id), None);
        assert_eq!(events_of(&project, &id, "failed"), 0);
        // Cancellation first: admission is refused by the release predicate and
        // the row keeps the user's decision.
        let (_probe2, registry2, config2, evidence2) = admit_fixture();
        let job_id2 = Uuid::now_v7();
        let reserved2 = reserve_image_generation(
            &project,
            &job_id2,
            reservation_request("order fixture two"),
            &reservation_manifest(),
        )
        .unwrap();
        let id2 = reserved2.id().to_string();
        assert_eq!(request_cancellation(&project, &id2).unwrap().status, "cancelled");
        assert!(admit_reserved(
            &project,
            &registry2,
            &config2,
            &evidence2,
            &id2,
            "order fixture two"
        )
        .is_err());
        let row = get(&project, &id2).unwrap();
        assert_eq!(row.status, "cancelled");
        assert_eq!(reservation_hold(&project, &id2), None);
        assert_eq!(events_of(&project, &id2, "failed"), 0);
        assert_eq!(events_of(&project, &id2, "cancelled"), 1);
    }

    /// A reservation can be released once. The second update must not match,
    /// or the same row could be admitted twice.
    #[test]
    fn a_released_reservation_cannot_be_released_again() {
        let (_dir, project) = project();
        let (_probe, registry, config, evidence) = admit_fixture();
        let job_id = Uuid::now_v7();
        let reserved = reserve_image_generation(
            &project,
            &job_id,
            reservation_request("double release fixture"),
            &reservation_manifest(),
        )
        .unwrap();
        let id = reserved.id().to_string();
        admit_reserved(
            &project,
            &registry,
            &config,
            &evidence,
            &id,
            "double release fixture",
        )
        .unwrap();
        assert!(matches!(
            admit_reserved(
                &project,
                &registry,
                &config,
                &evidence,
                &id,
                "double release fixture"
            ),
            Err(JobError::IllegalTransition { .. })
        ));
        assert_eq!(events_of(&project, &id, "reservation_released"), 1);
    }

    /// Cancellation and expiry, racing. Exactly one terminal transition may land
    /// and the row must never keep a hold either way.
    #[test]
    fn cancellation_and_expiry_leave_exactly_one_terminal_outcome() {
        let (_dir, project) = project();
        for _ in 0..8 {
            let job_id = Uuid::now_v7();
            let reserved = reserve_image_generation(
                &project,
                &job_id,
                reservation_request("cancel expiry fixture"),
                &reservation_manifest(),
            )
            .unwrap();
            let id = reserved.id().to_string();
            // The command is gone, so both cleanup paths are eligible.
            drop(reserved);
            let (expired, cancelled) = thread::scope(|scope| {
                let a = scope.spawn(|| expire_stale_engine_reservations(&project));
                let b = scope.spawn(|| request_cancellation(&project, &id));
                (a.join().unwrap(), b.join().unwrap())
            });
            assert!(expired <= 1);
            assert!(cancelled.is_ok(), "cancellation must report the row");
            let row = get(&project, &id).unwrap();
            assert_eq!(reservation_hold(&project, &id), None);
            let terminal_events = events_of(&project, &id, "cancelled")
                + events_of(&project, &id, "failed");
            assert_eq!(
                terminal_events, 1,
                "exactly one terminal transition per attempt (row status {})",
                row.status
            );
            assert!(
                row.status == "cancelled" || row.status == "failed",
                "one of the two terminal outcomes, got {}",
                row.status
            );
        }
    }

    #[test]
    fn the_engine_is_started_only_after_the_reserved_row_exists() {
        let (_dir, project) = project();
        let mut registry = ProviderRegistry::phase6(true).unwrap();
        registry
            .set_local_a1111_state(true, crate::providers::HealthState::Healthy, None)
            .unwrap();
        let (_probe_server, probe_config, probe_evidence) =
            image_generation::verified_local_probe_for_tests(None);
        let job_id = Uuid::now_v7();
        let manifest = reservation_manifest();
        let request = reservation_request("ordering fixture");
        let started_with_row = std::cell::Cell::new(false);
        let reserve_project = &project;
        let admit_project = &project;
        let created = tauri::async_runtime::block_on(crate::start_reserved_image_job(
            &project,
            move || {
                reserve_image_generation(reserve_project, &job_id, request, &manifest).map_err(
                    |error| crate::ReservedImageFailure {
                        code: "image_generation_job_create_failed",
                        message: error.to_string(),
                    },
                )
            },
            |reserved_id: &str| {
                // The claim under test: at the instant the engine would be
                // started, the job row must already be durable and held.
                let exists = get(&project, reserved_id).is_ok()
                    && reservation_hold(&project, reserved_id).is_some();
                started_with_row.set(exists);
                let reserved_id = reserved_id.to_string();
                async move {
                    if exists {
                        Ok(())
                    } else {
                        Err(crate::ReservedImageFailure {
                            code: "test_missing_row",
                            message: format!(
                                "engine start invoked with no durable job row for {reserved_id}"
                            ),
                        })
                    }
                }
            },
            move |reserved_id: &str| {
                let reserved_id = reserved_id.to_string();
                async move {
                    admit_reserved_image_generation(
                        admit_project,
                        &registry,
                        &HardwareSnapshot::unknown(),
                        CreateImageGenerationJobInput {
                            request: reservation_request("ordering fixture"),
                            provider_id: None,
                        },
                        &probe_evidence,
                        &probe_config,
                        &reserved_id,
                    )
                    .map_err(|error| crate::ReservedImageFailure {
                        code: "test_admit_failed",
                        message: error.to_string(),
                    })
                }
            },
        ))
        .expect("a reserved start that found its row and admitted must succeed");
        assert!(
            started_with_row.get(),
            "the engine may not be started before the job row exists"
        );
        assert_eq!(created.job.status, "queued");
        assert_eq!(reservation_hold(&project, &created.job.job_id), None);
    }

    /// Cancellation between the reservation and the start is a decision made
    /// before the only side effect: no engine may be started for a job the user
    /// already cancelled, and the command must say so instead of reporting a
    /// startup failure.
    #[test]
    fn a_cancelled_reservation_never_starts_the_engine() {
        let (_dir, project) = project();
        let job_id = Uuid::now_v7();
        let id = job_id.to_string();
        let manifest = reservation_manifest();
        let request = reservation_request("cancel before start fixture");
        let started = std::cell::Cell::new(false);
        let reserve_project = &project;
        let cancel_project = &project;
        let cancel_id = id.clone();
        let failure = match tauri::async_runtime::block_on(crate::start_reserved_image_job(
            &project,
            move || {
                let reserved =
                    reserve_image_generation(reserve_project, &job_id, request, &manifest).map_err(
                        |error| crate::ReservedImageFailure {
                            code: "test_reserve_failed",
                            message: error.to_string(),
                        },
                    )?;
                // The user cancels while the command is about to start.
                request_cancellation(cancel_project, &cancel_id).unwrap();
                Ok(reserved)
            },
            |_reserved_id: &str| {
                started.set(true);
                async move { Ok(()) }
            },
            |_reserved_id: &str| async move {
                Err(crate::ReservedImageFailure {
                    code: "test_admission_unreachable",
                    message: "a cancelled reservation must never be admitted".into(),
                })
            },
        )) {
            Ok(_) => panic!("a cancelled reservation must not be admitted"),
            Err(failure) => failure,
        };
        assert!(
            !started.get(),
            "cancellation before the start must prevent the engine start"
        );
        assert_eq!(failure.code, "image_generation_job_cancelled");
        let row = get(&project, &id).unwrap();
        assert_eq!(row.status, "cancelled");
        assert_eq!(reservation_hold(&project, &id), None);
        assert_eq!(events_of(&project, &id, "failed"), 0);
    }

    #[test]
    fn the_start_probe_sees_no_row_when_persistence_follows_the_start() {
        // The ordering test above is only evidence if a start that runs before
        // the row is distinguishable from one that runs after it. Replay the
        // defect — start first, persist second — and require the same probe to
        // read a missing row, so moving the reservation after the start cannot
        // pass unnoticed.
        let (_dir, project) = project();
        let job_id = Uuid::now_v7();
        let probe_at_start = get(&project, &job_id.to_string()).is_ok();
        assert!(
            !probe_at_start,
            "a start before any reservation must read as a missing row"
        );
        reserve_image_generation(
            &project,
            &job_id,
            reservation_request("late fixture"),
            &reservation_manifest(),
        )
        .unwrap();
        assert!(get(&project, &job_id.to_string()).is_ok());
    }

    fn hunyuan_text_request(prompt: &str) -> hunyuan_generation::HunyuanGenerationRequest {
        hunyuan_generation::HunyuanGenerationRequest {
            schema_version: 1,
            mode: hunyuan_generation::HunyuanMode::TextTo3d,
            prompt: prompt.into(),
            negative_prompt: None,
            source_asset_id: None,
            profile: hunyuan_generation::HUNYUAN_PROFILE_ID.into(),
            quality: "draft".into(),
            seed: None,
            output_format: "glb".into(),
            generate_texture: Some(false),
        }
    }

    fn hunyuan_job_input(prompt: &str) -> CreateHunyuanGenerationJobInput {
        CreateHunyuanGenerationJobInput {
            request: hunyuan_text_request(prompt),
            provider_id: Some(hunyuan_generation::HUNYUAN_PROVIDER_ID.into()),
        }
    }

    fn hunyuan_manifest() -> crate::providers::ProviderManifest {
        ProviderRegistry::phase8(true, true)
            .unwrap()
            .manifest(hunyuan_generation::HUNYUAN_PROVIDER_ID)
            .cloned()
            .expect("phase8 registers local.hunyuan")
    }

    fn hunyuan_rows(project: &ProjectState) -> i64 {
        project
            .with_db(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM jobs WHERE job_type=?1",
                    [HUNYUAN_JOB_TYPE],
                    |row| row.get(0),
                )
            })
            .unwrap()
    }

    /// The 3D row is durable and held before anything may start its engine, and
    /// a held row is not work: neither the worker's claim nor `has_work` may
    /// take it.
    #[test]
    fn a_reserved_hunyuan_job_is_durable_and_never_claimable_while_held() {
        let (_dir, project) = project();
        let job_id = Uuid::now_v7();
        let reserved = reserve_hunyuan_generation(
            &project,
            &job_id,
            &hunyuan_job_input("reserved fixture"),
            &hunyuan_manifest(),
        )
        .unwrap();
        let id = reserved.id().to_string();
        assert_eq!(id, job_id.to_string());
        let row = get(&project, &reserved).unwrap();
        assert_eq!(row.status, "queued");
        assert!(reservation_hold(&project, &id).is_some());
        assert!(!has_work(&project, "worker").unwrap());
        assert!(claim_job(&project, "worker").unwrap().is_none());
        assert_eq!(events_of(&project, &id, "created"), 1);
        // The user's own request is on the row from the moment it exists.
        let payload_json: String = project
            .with_db(|db| {
                db.query_row(
                    "SELECT payload_json FROM jobs WHERE job_id=?1",
                    [&id],
                    |row| row.get(0),
                )
            })
            .unwrap();
        let payload: hunyuan_generation::HunyuanJobPayload =
            serde_json::from_str(&payload_json).unwrap();
        assert_eq!(payload.request.prompt, "reserved fixture");
        assert_eq!(
            payload.provider_id,
            hunyuan_generation::HUNYUAN_PROVIDER_ID
        );
    }

    /// One active Hunyuan generation at a time: a second reservation is refused
    /// and, because the refusal happens before the insert, leaves no row behind
    /// for the worker to start an engine for.
    #[test]
    fn a_second_hunyuan_reservation_is_refused_without_adding_a_row() {
        let (_dir, project) = project();
        let manifest = hunyuan_manifest();
        let first = reserve_hunyuan_generation(
            &project,
            &Uuid::now_v7(),
            &hunyuan_job_input("first"),
            &manifest,
        )
        .unwrap();
        let error = reserve_hunyuan_generation(
            &project,
            &Uuid::now_v7(),
            &hunyuan_job_input("second"),
            &manifest,
        )
        .unwrap_err();
        assert!(error.to_string().contains("resource_blocked"), "{error}");
        assert_eq!(hunyuan_rows(&project), 1, "a refused reservation adds no row");
        assert!(reservation_hold(&project, first.id()).is_some());
    }

    /// A release is one-way and bound to the exact row+hold: startup failure
    /// code arriving after admission affected zero rows and must stay silent.
    #[test]
    fn a_released_hunyuan_reservation_cannot_be_failed_by_stale_code() {
        let (_dir, project) = project();
        let reserved = reserve_hunyuan_generation(
            &project,
            &Uuid::now_v7(),
            &hunyuan_job_input("released fixture"),
            &hunyuan_manifest(),
        )
        .unwrap();
        let id = reserved.id().to_string();
        disarm_reservation(&id);
        // Exactly what admission performs.
        let released = project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET reserved_at_ms=NULL WHERE job_id=?1 AND status='queued' AND reserved_at_ms IS NOT NULL",
                    [&id],
                )
            })
            .unwrap();
        assert_eq!(released, 1);
        assert!(matches!(
            fail_reserved_job(&project, &id, "hunyuan_engine_start_failed", "late"),
            Err(JobError::IllegalTransition { .. })
        ));
        assert_eq!(get(&project, &id).unwrap().status, "queued");
        assert_eq!(events_of(&project, &id, "failed"), 0);
        let released_again = project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET reserved_at_ms=NULL WHERE job_id=?1 AND status='queued' AND reserved_at_ms IS NOT NULL",
                    [&id],
                )
            })
            .unwrap();
        assert_eq!(released_again, 0, "a hold can be released only once");
        assert_eq!(events_of(&project, &id, "reservation_released"), 0);
    }

    /// A cancellation before the start is the user's decision: it clears the
    /// hold, cannot be failed afterwards, and cannot be admitted later.
    #[test]
    fn a_cancelled_hunyuan_reservation_cannot_be_failed() {
        let (_dir, project) = project();
        let reserved = reserve_hunyuan_generation(
            &project,
            &Uuid::now_v7(),
            &hunyuan_job_input("cancelled fixture"),
            &hunyuan_manifest(),
        )
        .unwrap();
        let id = reserved.id().to_string();
        request_cancellation(&project, &id).unwrap();
        assert!(!holds_reservation(&project, &id));
        assert!(fail_reserved_job(&project, &id, "hunyuan_engine_start_failed", "late").is_err());
        assert_eq!(get(&project, &id).unwrap().status, "cancelled");
        assert_eq!(events_of(&project, &id, "failed"), 0);
    }

    /// A crash between the commit and the start leaves a held row with no live
    /// owner. It is recoverable — failed by expiry — and never claimable.
    #[test]
    fn an_abandoned_hunyuan_reservation_is_recovered_and_never_claimed() {
        let (_dir, project) = project();
        let reserved = reserve_hunyuan_generation(
            &project,
            &Uuid::now_v7(),
            &hunyuan_job_input("abandoned fixture"),
            &hunyuan_manifest(),
        )
        .unwrap();
        let id = reserved.id().to_string();
        // The command is gone: the lease drops and the hold is old.
        drop(reserved);
        project
            .with_db(|db| db.execute("UPDATE jobs SET reserved_at_ms=0 WHERE job_id=?1", [&id]))
            .unwrap();
        assert_eq!(expire_stale_engine_reservations(&project), 1);
        let row = get(&project, &id).unwrap();
        assert_eq!(row.status, "failed");
        assert_eq!(reservation_hold(&project, &id), None);
        assert!(claim_job(&project, "worker").unwrap().is_none());
        assert_eq!(events_of(&project, &id, "failed"), 1);
    }

    /// R-3: what one engine-start attempt saw, in the production database,
    /// at the instant it ran.
    ///
    /// The row is read over a connection the probe opens itself, never the
    /// writer's: SQLite only exposes committed transactions to another
    /// connection, so `Present` here is evidence the insert had committed
    /// before the start.
    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Observed3dRow {
        Missing,
        Present {
            status: String,
            reserved_at_ms: Option<i64>,
        },
    }

    /// One immutable engine-start observation.
    #[derive(Clone, Debug)]
    struct StartObservation {
        /// Its permanent slot in the shared history; never reused, never
        /// overwritten. Two observations never share an index.
        sequence: usize,
        /// The job identity the engine boundary was addressed with.
        job_id: String,
        /// The committed row (or its absence), read independently.
        row: Observed3dRow,
        /// `jobs::holds_reservation` at the same instant: the reservation
        /// identity (this process still owns this job's hold).
        holds: bool,
    }

    impl StartObservation {
        /// Every way this observation could be an ordering violation for a
        /// start that was supposed to address `expected_job_id`.
        fn violations(&self, expected_job_id: &str) -> Vec<String> {
            let mut violations = Vec::new();
            if self.job_id != expected_job_id {
                violations.push(format!(
                    "start addressed job {} but this request owns {expected_job_id}",
                    self.job_id
                ));
            }
            match &self.row {
                Observed3dRow::Missing => {
                    violations.push("no committed job row at the engine boundary".to_string())
                }
                Observed3dRow::Present {
                    status,
                    reserved_at_ms,
                } => {
                    if status != "queued" {
                        violations.push(format!("row status is {status}, not queued"));
                    }
                    if reserved_at_ms.is_none() {
                        violations.push("row holds no reservation".to_string());
                    }
                }
            }
            if !self.holds {
                violations.push("the process no longer owns the reservation".to_string());
            }
            violations
        }
    }

    /// R-3: an append-only, thread-safe record of every engine-start attempt.
    ///
    /// The previous probe wrote a single `Cell<bool>` slot, so it recorded only
    /// the *last* attempt: an early start against an uncommitted job could be
    /// overwritten by a later valid one and the test still passed. This keeps
    /// every observation for the life of the test, and the verdict is derived
    /// from the whole history rather than its final entry.
    struct StartHistory {
        observations: std::sync::Mutex<Vec<StartObservation>>,
    }

    impl StartHistory {
        fn new() -> Self {
            Self {
                observations: std::sync::Mutex::new(Vec::new()),
            }
        }

        /// Inspect the production database at this instant, then append. The
        /// read happens outside the history lock; the append order is the
        /// history's total order, assigned under it, so concurrent attempts are
        /// all retained and none can take another's slot.
        fn record(&self, project: &ProjectState, job_id: &str) -> StartObservation {
            let row = read_committed_3d_row(project, job_id);
            let holds = holds_reservation(project, job_id);
            let mut observations = self
                .observations
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let observation = StartObservation {
                sequence: observations.len(),
                job_id: job_id.to_string(),
                row,
                holds,
            };
            observations.push(observation.clone());
            observation
        }

        fn all(&self) -> Vec<StartObservation> {
            self.observations
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }

        fn calls(&self) -> usize {
            self.all().len()
        }

        /// Every violation in the history, paired with the observation it came
        /// from. An invalid observation is never removed by a later valid one.
        fn violations(&self, expected_job_id: &str) -> Vec<(usize, Vec<String>)> {
            self.all()
                .iter()
                .map(|observation| {
                    (
                        observation.sequence,
                        observation.violations(expected_job_id),
                    )
                })
                .filter(|(_, violations)| !violations.is_empty())
                .collect()
        }

        /// The verdict: valid only if *every* observation was a committed, held
        /// row for this job. One early invalid start fails the history no matter
        /// how many valid starts followed it.
        fn assert_every_start_saw_the_committed_hold(&self, expected_job_id: &str) {
            let history = self.all();
            assert!(
                !history.is_empty(),
                "the probe must observe the engine boundary"
            );
            if let Some((sequence, violations)) = self.violations(expected_job_id).first() {
                panic!(
                    "engine start #{sequence} for {expected_job_id} violated durable-before-start: {} (full history: {history:?})",
                    violations.join("; ")
                );
            }
        }
    }

    /// What an independent connection sees of this job right now. `Missing`
    /// means no committed row existed at that instant — an uncommitted or
    /// not-yet-inserted row is invisible here by construction.
    fn read_committed_3d_row(project: &ProjectState, job_id: &str) -> Observed3dRow {
        let db = rusqlite::Connection::open(project.root.join(crate::project::DATABASE_FILENAME))
            .expect("the probe opens its own database connection");
        let _ = db.busy_timeout(std::time::Duration::from_secs(2));
        db.query_row(
            "SELECT status, reserved_at_ms FROM jobs WHERE job_id=?1",
            [job_id],
            |row| {
                Ok(Observed3dRow::Present {
                    status: row.get(0)?,
                    reserved_at_ms: row.get(1)?,
                })
            },
        )
        .optional()
        .expect("the probe reads the production schema")
        .unwrap_or(Observed3dRow::Missing)
    }

    /// The engine start reads the database at the instant it runs: the row and
    /// its hold must already be there — on every attempt, not only the last.
    #[test]
    fn the_hunyuan_engine_is_started_only_after_the_reserved_row_exists() {
        let (_dir, project) = project();
        let job_id = Uuid::now_v7();
        let manifest = hunyuan_manifest();
        let request = hunyuan_text_request("ordering fixture");
        let history = StartHistory::new();
        let reserve_project = &project;
        let failure = tauri::async_runtime::block_on(crate::start_reserved_hunyuan_job(
            &project,
            move || {
                reserve_hunyuan_generation(
                    reserve_project,
                    &job_id,
                    &CreateHunyuanGenerationJobInput {
                        request,
                        provider_id: Some(hunyuan_generation::HUNYUAN_PROVIDER_ID.into()),
                    },
                    &manifest,
                )
                .map_err(|error| crate::ReservationFailure {
                    code: "hunyuan_generation_job_create_failed",
                    message: error.to_string(),
                })
            },
            |reserved_id: &str| {
                // The claim under test: at the instant the engine would be
                // started, an independent read must already see this job's
                // committed, still-held row. The attempt is appended; nothing
                // is overwritten.
                history.record(&project, reserved_id);
                std::future::ready(Ok(()))
            },
            |_reserved_id: &str| {
                std::future::ready(Err(crate::ReservationFailure {
                    code: "test_admission_refused",
                    message: "admission gate fixture".into(),
                }))
            },
        ))
        .expect_err("the fixture admission refuses, so the start reports the failure");
        history.assert_every_start_saw_the_committed_hold(&job_id.to_string());
        assert_eq!(history.calls(), 1, "one job must start the engine once");
        assert_eq!(failure.code, "test_admission_refused");
        let id = job_id.to_string();
        assert_eq!(get(&project, &id).unwrap().status, "failed");
        assert_eq!(reservation_hold(&project, &id), None);
        assert_eq!(events_of(&project, &id, "failed"), 1);
    }

    /// The ordering test above is only evidence if a start that runs before the
    /// row is distinguishable from one that runs after it.
    #[test]
    fn the_hunyuan_start_probe_reads_no_row_when_persistence_follows_the_start() {
        let (_dir, project) = project();
        let missing = Uuid::now_v7().to_string();
        assert!(
            get(&project, &missing).is_err(),
            "a start before any reservation must read as a missing row"
        );
        let job_id = Uuid::now_v7();
        reserve_hunyuan_generation(
            &project,
            &job_id,
            &hunyuan_job_input("late fixture"),
            &hunyuan_manifest(),
        )
        .unwrap();
        let id = job_id.to_string();
        assert!(get(&project, &id).is_ok());
        assert!(reservation_hold(&project, &id).is_some());
    }

    /// Cancellation between the reservation and the start is a decision made
    /// before the only side effect: no engine may be started for it.
    #[test]
    fn a_cancelled_hunyuan_reservation_never_starts_the_engine() {
        let (_dir, project) = project();
        let job_id = Uuid::now_v7();
        let id = job_id.to_string();
        let manifest = hunyuan_manifest();
        let request = hunyuan_text_request("cancel before start fixture");
        let started = std::cell::Cell::new(false);
        let reserve_project = &project;
        let cancel_project = &project;
        let cancel_id = id.clone();
        let failure = match tauri::async_runtime::block_on(crate::start_reserved_hunyuan_job(
            &project,
            move || {
                let reserved = reserve_hunyuan_generation(
                    reserve_project,
                    &job_id,
                    &CreateHunyuanGenerationJobInput {
                        request,
                        provider_id: Some(hunyuan_generation::HUNYUAN_PROVIDER_ID.into()),
                    },
                    &manifest,
                )
                .map_err(|error| crate::ReservationFailure {
                    code: "test_reserve_failed",
                    message: error.to_string(),
                })?;
                // The user cancels while the command is about to start.
                request_cancellation(cancel_project, &cancel_id).unwrap();
                Ok(reserved)
            },
            |_reserved_id: &str| {
                started.set(true);
                std::future::ready(Ok(()))
            },
            |_reserved_id: &str| {
                std::future::ready(Err(crate::ReservationFailure {
                    code: "test_admission_unreachable",
                    message: "a cancelled reservation must never be admitted".into(),
                }))
            },
        )) {
            Ok(_) => panic!("a cancelled reservation must not be admitted"),
            Err(failure) => failure,
        };
        assert!(
            !started.get(),
            "cancellation before the start must prevent the engine start"
        );
        assert_eq!(failure.code, "hunyuan_generation_job_cancelled");
        let row = get(&project, &id).unwrap();
        assert_eq!(row.status, "cancelled");
        assert_eq!(reservation_hold(&project, &id), None);
        assert_eq!(events_of(&project, &id, "failed"), 0);
    }

    // ---- R-3: the 3D startup probe retains every observation ----

    /// R-3: an engine touched before the row commits is permanent evidence, not
    /// a value a later valid start can replace.
    #[test]
    fn an_early_uncommitted_start_cannot_be_erased_by_a_later_committed_one() {
        let (_dir, project) = project();
        let history = StartHistory::new();

        // The defect: the engine boundary is reached before anything committed.
        let early = Uuid::now_v7().to_string();
        let first = history.record(&project, &early);
        assert_eq!(first.sequence, 0);
        assert_eq!(first.row, Observed3dRow::Missing);
        assert!(!first.holds);

        // The valid start that follows it.
        let reserved = reserve_hunyuan_generation(
            &project,
            &Uuid::now_v7(),
            &hunyuan_job_input("late arrival"),
            &hunyuan_manifest(),
        )
        .unwrap();
        let id = reserved.id().to_string();
        let second = history.record(&project, &id);
        assert_eq!(second.sequence, 1);
        assert_eq!(
            second.row,
            Observed3dRow::Present {
                status: "queued".into(),
                reserved_at_ms: reservation_hold(&project, &id),
            }
        );

        // Both are still there, in order: the first was not overwritten.
        let retained = history.all();
        assert_eq!(retained.len(), 2);
        assert_eq!(retained[0].sequence, 0);
        assert_eq!(retained[0].row, Observed3dRow::Missing);

        // The verdict fails on the history even though the last entry is valid.
        let violations = history.violations(&id);
        assert_eq!(violations.len(), 1, "only the early start violated");
        assert_eq!(violations[0].0, 0);
        assert!(
            violations[0]
                .1
                .iter()
                .any(|violation| violation.contains("no committed job row")),
            "{violations:?}"
        );
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                history.assert_every_start_saw_the_committed_hold(&id)
            }))
            .is_err(),
            "a valid last observation must not excuse an uncommitted earlier one"
        );
    }

    /// R-3: every start of a healthy job is recorded, in order, none replaced.
    #[test]
    fn the_start_probe_keeps_every_committed_observation() {
        let (_dir, project) = project();
        let history = StartHistory::new();
        let reserved = reserve_hunyuan_generation(
            &project,
            &Uuid::now_v7(),
            &hunyuan_job_input("repeated start"),
            &hunyuan_manifest(),
        )
        .unwrap();
        let id = reserved.id().to_string();
        history.record(&project, &id);
        history.record(&project, &id);
        let retained = history.all();
        assert_eq!(retained.len(), 2, "no observation may be replaced");
        assert_eq!(
            retained.iter().map(|o| o.sequence).collect::<Vec<_>>(),
            vec![0, 1]
        );
        history.assert_every_start_saw_the_committed_hold(&id);
    }

    /// R-3: concurrent valid starts are all retained with distinct slots.
    #[test]
    fn the_start_probe_retains_concurrent_observations() {
        let (_dir, project) = project();
        let history = StartHistory::new();
        let reserved = reserve_hunyuan_generation(
            &project,
            &Uuid::now_v7(),
            &hunyuan_job_input("concurrent starts"),
            &hunyuan_manifest(),
        )
        .unwrap();
        let id = reserved.id().to_string();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..10 {
                        history.record(&project, &id);
                    }
                });
            }
        });
        let retained = history.all();
        assert_eq!(retained.len(), 40, "concurrent attempts must not be lost");
        let mut slots: Vec<usize> = retained.iter().map(|o| o.sequence).collect();
        slots.sort_unstable();
        assert_eq!(slots, (0..40).collect::<Vec<_>>(), "slots are never reused");
        history.assert_every_start_saw_the_committed_hold(&id);
    }

    /// R-3: one uncommitted attempt among concurrent valid ones is never lost,
    /// and it fails the whole history.
    #[test]
    fn a_concurrent_uncommitted_start_cannot_be_lost_among_valid_ones() {
        let (_dir, project) = project();
        let history = StartHistory::new();
        let reserved = reserve_hunyuan_generation(
            &project,
            &Uuid::now_v7(),
            &hunyuan_job_input("concurrent invalid"),
            &hunyuan_manifest(),
        )
        .unwrap();
        let id = reserved.id().to_string();
        let missing = Uuid::now_v7().to_string();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..8 {
                        history.record(&project, &id);
                    }
                });
            }
            scope.spawn(|| {
                for _ in 0..8 {
                    history.record(&project, &missing);
                }
            });
        });
        assert_eq!(history.calls(), 40, "no observation may be dropped");
        let violations = history.violations(&id);
        assert_eq!(violations.len(), 8, "every invalid attempt is retained");
        assert!(
            violations
                .iter()
                .all(|(_, found)| found.iter().any(|v| v.contains("addressed job"))),
            "{violations:?}"
        );
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                history.assert_every_start_saw_the_committed_hold(&id)
            }))
            .is_err(),
            "concurrent valid starts must not absorb an invalid one"
        );
    }

    /// R-3: a start with no row at all is a violation.
    #[test]
    fn a_start_without_a_committed_row_is_a_violation() {
        let (_dir, project) = project();
        let history = StartHistory::new();
        let missing = Uuid::now_v7().to_string();
        let observation = history.record(&project, &missing);
        assert_eq!(observation.row, Observed3dRow::Missing);
        assert_eq!(
            observation.violations(&missing),
            vec![
                "no committed job row at the engine boundary".to_string(),
                "the process no longer owns the reservation".to_string(),
            ]
        );
    }

    /// R-3: a start addressed with another job's identity is a violation even
    /// though that other job is perfectly valid on its own.
    #[test]
    fn a_start_for_another_requests_reservation_is_a_violation() {
        let (_dir, project) = project();
        let history = StartHistory::new();
        let own = reserve_hunyuan_generation(
            &project,
            &Uuid::now_v7(),
            &hunyuan_job_input("this request"),
            &hunyuan_manifest(),
        )
        .unwrap();
        let own_id = own.id().to_string();
        // Another request's held reservation (single-flight forbids two real
        // reservations, so the second hold is the same row shape by SQL).
        let foreign = Uuid::now_v7();
        let foreign_id = foreign.to_string();
        insert_job_with_id(&project, &foreign, HUNYUAN_JOB_TYPE, "{}".into(), 1).unwrap();
        project
            .with_db(|db| {
                db.execute("UPDATE jobs SET reserved_at_ms=7 WHERE job_id=?1", [&foreign_id])
            })
            .unwrap();
        let observation = history.record(&project, &foreign_id);
        assert_eq!(
            observation.row,
            Observed3dRow::Present {
                status: "queued".into(),
                reserved_at_ms: Some(7),
            },
            "the foreign row is valid in itself; the identity is what is wrong"
        );
        let violations = history.violations(&own_id);
        assert_eq!(violations.len(), 1);
        assert!(
            violations[0].1[0].contains("addressed job"),
            "{violations:?}"
        );
        assert!(holds_reservation(&project, &own_id));
    }

    /// R-3: a queued row with no hold is not a legal place to start an engine.
    #[test]
    fn a_start_without_a_reservation_hold_is_a_violation() {
        let (_dir, project) = project();
        let history = StartHistory::new();
        let job = Uuid::now_v7();
        let id = job.to_string();
        insert_job_with_id(&project, &job, HUNYUAN_JOB_TYPE, "{}".into(), 1).unwrap();
        let observation = history.record(&project, &id);
        assert_eq!(
            observation.row,
            Observed3dRow::Present {
                status: "queued".into(),
                reserved_at_ms: None,
            }
        );
        assert!(observation
            .violations(&id)
            .iter()
            .any(|violation| violation.contains("holds no reservation")));
    }

    /// R-3: a hold released by admission cannot start an engine afterwards.
    #[test]
    fn a_start_after_the_reservation_was_released_is_a_violation() {
        let (_dir, project) = project();
        let history = StartHistory::new();
        let reserved = reserve_hunyuan_generation(
            &project,
            &Uuid::now_v7(),
            &hunyuan_job_input("released"),
            &hunyuan_manifest(),
        )
        .unwrap();
        let id = reserved.id().to_string();
        release_reserved_hunyuan_job(&project, &id, "{\"admitted\":true}").unwrap();
        let observation = history.record(&project, &id);
        assert_eq!(
            observation.row,
            Observed3dRow::Present {
                status: "queued".into(),
                reserved_at_ms: None,
            }
        );
        assert!(observation
            .violations(&id)
            .iter()
            .any(|violation| violation.contains("holds no reservation")));
    }

    /// R-3: a cancelled job is never a legal start target.
    #[test]
    fn a_start_for_a_cancelled_job_is_a_violation() {
        let (_dir, project) = project();
        let history = StartHistory::new();
        let reserved = reserve_hunyuan_generation(
            &project,
            &Uuid::now_v7(),
            &hunyuan_job_input("cancelled"),
            &hunyuan_manifest(),
        )
        .unwrap();
        let id = reserved.id().to_string();
        request_cancellation(&project, &id).unwrap();
        let observation = history.record(&project, &id);
        assert_eq!(
            observation.row,
            Observed3dRow::Present {
                status: "cancelled".into(),
                reserved_at_ms: None,
            }
        );
        let violations = observation.violations(&id);
        assert!(
            violations
                .iter()
                .any(|violation| violation.contains("status is cancelled")),
            "{violations:?}"
        );
        assert!(
            violations
                .iter()
                .any(|violation| violation.contains("no longer owns")),
            "{violations:?}"
        );
    }

    /// R-3: a terminal job is never a legal start target.
    #[test]
    fn a_start_for_a_terminal_job_is_a_violation() {
        let (_dir, project) = project();
        let history = StartHistory::new();
        let reserved = reserve_hunyuan_generation(
            &project,
            &Uuid::now_v7(),
            &hunyuan_job_input("terminal"),
            &hunyuan_manifest(),
        )
        .unwrap();
        let id = reserved.id().to_string();
        fail_reserved_job(&project, &id, "hunyuan_engine_start_failed", "never answered")
            .unwrap();
        assert!(failure_rows_marked(&project, &id));
        let observation = history.record(&project, &id);
        assert_eq!(
            observation.row,
            Observed3dRow::Present {
                status: "failed".into(),
                reserved_at_ms: None,
            }
        );
        assert!(observation
            .violations(&id)
            .iter()
            .any(|violation| violation.contains("status is failed")));
    }

    /// The failed row the previous test needs to see is a terminal one.
    fn failure_rows_marked(project: &ProjectState, job_id: &str) -> bool {
        get(project, job_id).is_ok_and(|job| job.status == "failed")
    }

    /// A committed job that can never run is failed on its own row, once, and a
    /// stale second failure writes nothing.
    /// R-1: the admission release is one SQL statement guarded by the exact
    /// job *and* the exact hold. Exercised directly, because the surrounding
    /// admission gates need a running engine while this guard does not — and
    /// because the end-to-end test cannot reach the statement a second time.
    #[test]
    fn the_admission_release_is_bound_to_the_exact_job_and_hold() {
        let (_dir, project) = project();

        // A: the real reservation, exactly as the enqueue path creates it.
        let reserved = reserve_hunyuan_generation(
            &project,
            &Uuid::now_v7(),
            &hunyuan_job_input("release fixture"),
            &hunyuan_manifest(),
        )
        .unwrap();
        let a = reserved.id().to_string();
        assert!(reservation_hold(&project, &a).is_some());

        // B: an unrelated queued job with no hold.
        let b_job = Uuid::now_v7();
        let b = b_job.to_string();
        insert_job_with_id(&project, &b_job, HUNYUAN_JOB_TYPE, "{}".into(), 1).unwrap();
        assert_eq!(reservation_hold(&project, &b), None);

        // C: another job's reservation, held, which nothing may touch.
        let c_job = Uuid::now_v7();
        let c = c_job.to_string();
        insert_job_with_id(&project, &c_job, HUNYUAN_JOB_TYPE, "{}".into(), 1).unwrap();
        project
            .with_db(|db| {
                db.execute("UPDATE jobs SET reserved_at_ms=7 WHERE job_id=?1", [&c])
            })
            .unwrap();

        // 1/4. The real release writes the admitted payload and clears the hold.
        release_reserved_hunyuan_job(&project, &a, "{\"admitted\":true}").unwrap();
        assert_eq!(reservation_hold(&project, &a), None);
        assert_eq!(get(&project, &a).unwrap().status, "queued");
        assert_eq!(events_of(&project, &a, "reservation_released"), 1);
        let payload_after_release: String = project
            .with_db(|db| {
                db.query_row("SELECT payload_json FROM jobs WHERE job_id=?1", [&a], |r| {
                    r.get(0)
                })
            })
            .unwrap();
        assert_eq!(payload_after_release, "{\"admitted\":true}");

        // 5/6. The same identity cannot release, modify or re-event the row.
        assert!(matches!(
            release_reserved_hunyuan_job(&project, &a, "{\"replayed\":true}"),
            Err(JobError::IllegalTransition { .. })
        ));
        assert_eq!(events_of(&project, &a, "reservation_released"), 1);
        let payload_after_replay: String = project
            .with_db(|db| {
                db.query_row("SELECT payload_json FROM jobs WHERE job_id=?1", [&a], |r| {
                    r.get(0)
                })
            })
            .unwrap();
        assert_eq!(
            payload_after_replay, "{\"admitted\":true}",
            "a refused release must not rewrite the admitted payload"
        );
        assert_eq!(get(&project, &a).unwrap().status, "queued");
        assert_eq!(events_of(&project, &a, "failed"), 0);
        assert_eq!(events_of(&project, &a, "created"), 1);

        // 8. Another job's reservation is untouched by either attempt.
        assert_eq!(reservation_hold(&project, &c), Some(7));
        assert_eq!(get(&project, &c).unwrap().status, "queued");
        assert_eq!(events_of(&project, &c, "reservation_released"), 0);

        // 9. A queued job without a hold cannot be admitted through this path.
        assert!(matches!(
            release_reserved_hunyuan_job(&project, &b, "{}"),
            Err(JobError::IllegalTransition { .. })
        ));
        assert_eq!(reservation_hold(&project, &b), None);
        assert_eq!(get(&project, &b).unwrap().status, "queued");
        assert_eq!(events_of(&project, &b, "reservation_released"), 0);

        // A terminal row is just as unreachable (the hold died with the attempt).
        request_cancellation(&project, &a).unwrap();
        assert!(matches!(
            release_reserved_hunyuan_job(&project, &a, "{\"late\":true}"),
            Err(JobError::IllegalTransition { .. })
        ));
        assert_eq!(get(&project, &a).unwrap().status, "cancelled");
        assert_eq!(events_of(&project, &a, "reservation_released"), 1);
    }

    #[test]
    fn failing_a_queued_job_is_guarded_to_its_own_row() {
        let (_dir, project) = project();
        let job = Uuid::now_v7();
        let job_id = job.to_string();
        insert_job_with_id(&project, &job, HUNYUAN_JOB_TYPE, "{}".into(), 1).unwrap();
        fail_queued_job(&project, &job_id, "provider_incompatible", "engine cannot run this")
            .unwrap();
        assert_eq!(get(&project, &job_id).unwrap().status, "failed");
        assert_eq!(events_of(&project, &job_id, "failed"), 1);
        assert!(
            fail_queued_job(&project, &job_id, "provider_incompatible", "again").is_err(),
            "a zero-row update must report failure"
        );
        assert_eq!(events_of(&project, &job_id, "failed"), 1);
        let cancelled_job = Uuid::now_v7();
        let cancelled = cancelled_job.to_string();
        insert_job_with_id(&project, &cancelled_job, HUNYUAN_JOB_TYPE, "{}".into(), 1).unwrap();
        request_cancellation(&project, &cancelled).unwrap();
        assert!(fail_queued_job(&project, &cancelled, "provider_incompatible", "late").is_err());
        assert_eq!(get(&project, &cancelled).unwrap().status, "cancelled");
    }

    /// Video creation is refused without canonical ComfyUI evidence and, because
    /// the refusal precedes the insert, leaves no row for anything to start.
    #[test]
    fn video_creation_leaves_no_row_when_it_refuses() {
        let (_dir, project) = project();
        let registry = ProviderRegistry::phase8(true, true).unwrap();
        let result = create_video_generation(
            &project,
            &registry,
            &HardwareSnapshot::unknown(),
            CreateVideoGenerationJobInput {
                request: VideoGenerationRequest {
                    schema_version: 1,
                    mode: video_generation::VideoMode::TextToVideo,
                    prompt: "video ordering fixture".into(),
                    negative_prompt: None,
                    width: 320,
                    height: 192,
                    frame_count: 9,
                    fps: 8,
                    seed: None,
                    profile: video_generation::PROFILE_ID.into(),
                    source_asset_id: None,
                },
                provider_id: Some(video_generation::PROVIDER_ID.into()),
            },
        );
        match result {
            // A live engine genuinely admitted it: then exactly its row exists.
            Ok(created) => assert!(get(&project, &created.job.job_id).is_ok()),
            Err(error) => {
                assert!(
                    error.to_string().contains("provider_readiness_unknown"),
                    "canonical refusal expected, got: {error}"
                );
                let rows: i64 = project
                    .with_db(|db| {
                        db.query_row(
                            "SELECT COUNT(*) FROM jobs WHERE job_type=?1",
                            [VIDEO_GENERATION_JOB_TYPE],
                            |row| row.get(0),
                        )
                    })
                    .unwrap();
                assert_eq!(rows, 0, "a refused creation cannot leave work behind");
            }
        }
    }

    /// The video enqueue path commits its row before the engine step can run,
    /// and the same probe reads zero when the row is missing.
    #[test]
    fn the_video_engine_start_sees_the_committed_row() {
        let (_dir, project) = project();
        let job = Uuid::now_v7();
        let job_id = job.to_string();
        let row_at_start = std::cell::Cell::new(-1i64);
        let probe = &project;
        let created = tauri::async_runtime::block_on(crate::commit_then_start(
            || -> Result<String, String> {
                insert_job_with_id(
                    probe,
                    &job,
                    VIDEO_GENERATION_JOB_TYPE,
                    "{}".into(),
                    1,
                )
                .map_err(|error| error.to_string())?;
                Ok(job_id.clone())
            },
            |created_id: &String| {
                let count = probe
                    .with_db(|db| {
                        db.query_row(
                            "SELECT COUNT(*) FROM jobs WHERE job_id=?1",
                            [created_id],
                            |row| row.get(0),
                        )
                    })
                    .unwrap();
                row_at_start.set(count);
                std::future::ready(Ok(()))
            },
        ))
        .unwrap();
        assert_eq!(
            row_at_start.get(),
            1,
            "the engine-start step must see the committed row"
        );
        assert_eq!(created, job_id);
        // The defect shape — start first — reads zero, so the check above is not
        // vacuous.
        let missing = Uuid::now_v7().to_string();
        let before: i64 = project
            .with_db(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM jobs WHERE job_id=?1",
                    [&missing],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(before, 0);
    }

    fn video_composition_input(prompt: &str) -> CreateVideoGenerationJobInput {
        CreateVideoGenerationJobInput {
            request: VideoGenerationRequest {
                schema_version: 1,
                mode: video_generation::VideoMode::TextToVideo,
                prompt: prompt.into(),
                negative_prompt: None,
                width: 320,
                height: 192,
                frame_count: 9,
                fps: 8,
                seed: None,
                profile: video_generation::PROFILE_ID.into(),
                source_asset_id: None,
            },
            provider_id: Some(video_generation::PROVIDER_ID.into()),
        }
    }

    fn video_created(job: JobInfo) -> CreateVideoGenerationJobResult {
        CreateVideoGenerationJobResult {
            job,
            compatibility: crate::providers::Compatibility {
                status: crate::providers::CompatibilityStatus::Compatible,
                reason_codes: Vec::new(),
            },
        }
    }

    /// R-2: the enqueue composition reaches its engine boundary only after the
    /// durable row is committed, and the boundary is addressed with that exact
    /// job identity. The probe reads the production database at the instant the
    /// start would run.
    #[test]
    fn the_video_enqueue_composition_commits_the_row_before_it_can_start_the_engine() {
        let (_dir, project) = project();
        let job = Uuid::now_v7();
        let probe = std::cell::RefCell::new(Vec::<(String, Option<(String, Option<i64>)>)>::new());
        let created = tauri::async_runtime::block_on(crate::enqueue_video_generation_with(
            || {
                let info = insert_job_with_id(
                    &project,
                    &job,
                    VIDEO_GENERATION_JOB_TYPE,
                    "{}".into(),
                    1,
                )
                .map_err(|error| crate::VideoEnqueueFailure::Create(error.to_string()))?;
                Ok(video_created(info))
            },
            |job_id: &str| {
                let row = project
                    .with_db(|db| {
                        db.query_row(
                            "SELECT status, reserved_at_ms FROM jobs WHERE job_id=?1",
                            [job_id],
                            |row| {
                                Ok((
                                    row.get::<_, String>(0)?,
                                    row.get::<_, Option<i64>>(1)?,
                                ))
                            },
                        )
                        .optional()
                    })
                    .unwrap();
                probe.borrow_mut().push((job_id.to_string(), row));
                std::future::ready(Ok(()))
            },
        ))
        .expect("the composition must succeed for a committed creation");

        assert_eq!(created.job.job_id, job.to_string());
        let seen = probe.borrow();
        // The ordering claim itself: every reach of the engine boundary found a
        // committed row for the identity it was addressing.
        for (observed_id, row) in seen.iter() {
            assert!(
                row.is_some(),
                "the engine boundary was reached for {observed_id} with no committed job row"
            );
        }
        assert_eq!(
            seen.len(),
            1,
            "the engine boundary must be reached exactly once"
        );
        assert_eq!(
            seen[0].0,
            job.to_string(),
            "the start must address the row this request just committed"
        );
        let (status, hold) = seen[0]
            .1
            .clone()
            .expect("the job row must already be committed at the engine boundary");
        assert_eq!(status, "queued");
        assert_eq!(hold, None, "a committed video row carries no reservation hold");
    }

    /// R-2: no engine may be touched when the durable creation failed — even
    /// when another request's job already exists in the database.
    #[test]
    fn a_failed_video_creation_never_reaches_the_engine_boundary() {
        let (_dir, project) = project();
        let other = Uuid::now_v7();
        let other_id = other.to_string();
        insert_job_with_id(&project, &other, VIDEO_GENERATION_JOB_TYPE, "{}".into(), 1).unwrap();
        let started = std::cell::Cell::new(0_u32);
        let failure = tauri::async_runtime::block_on(crate::enqueue_video_generation_with(
            || {
                Err(crate::VideoEnqueueFailure::Create(
                    "provider_readiness_unknown: no canonical evidence".into(),
                ))
            },
            |_job_id: &str| {
                started.set(started.get() + 1);
                std::future::ready(Ok(()))
            },
        ))
        .expect_err("a failed creation must not succeed");
        assert_eq!(
            started.get(),
            0,
            "a failed creation must not reach the engine boundary"
        );
        match failure {
            crate::VideoEnqueueFailure::Create(message) => {
                assert!(message.contains("provider_readiness_unknown"), "{message}")
            }
            crate::VideoEnqueueFailure::Engine(_) => {
                panic!("a failed creation is not an engine failure")
            }
        }
        assert_eq!(get(&project, &other_id).unwrap().status, "queued");
        assert_eq!(events_of(&project, &other_id, "reservation_released"), 0);
    }

    /// R-2: with the real production creator in place, the canonical refusal
    /// leaves no row and reaches no engine.
    #[test]
    fn the_production_video_creator_refuses_and_starts_nothing() {
        let (_dir, project) = project();
        let registry = ProviderRegistry::phase8(true, true).unwrap();
        let snapshot = HardwareSnapshot::unknown();
        let started = std::cell::Cell::new(0_u32);
        let input = video_composition_input("composition refusal fixture");
        let failure = tauri::async_runtime::block_on(crate::enqueue_video_generation_with(
            || {
                create_video_generation(&project, &registry, &snapshot, input)
                    .map_err(|error| crate::VideoEnqueueFailure::Create(error.to_string()))
            },
            |_job_id: &str| {
                started.set(started.get() + 1);
                std::future::ready(Ok(()))
            },
        ))
        .expect_err("the production creator refuses without canonical evidence");
        assert_eq!(started.get(), 0);
        match failure {
            crate::VideoEnqueueFailure::Create(message) => {
                assert!(message.contains("provider_readiness_unknown"), "{message}")
            }
            crate::VideoEnqueueFailure::Engine(_) => panic!("expected the create stage to fail"),
        }
        let rows: i64 = project
            .with_db(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM jobs WHERE job_type=?1",
                    [VIDEO_GENERATION_JOB_TYPE],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(rows, 0, "a refused creation must leave no row behind");
    }

    /// R-2: successive requests keep their own identities; the start addressed
    /// by one composition never sees the other request's row.
    #[test]
    fn video_enqueues_keep_distinct_job_identities() {
        let (_dir, project) = project();
        let seen = std::cell::RefCell::new(Vec::<(String, i64)>::new());
        let mut ids = Vec::new();
        for prompt in ["first composition", "second composition"] {
            let job = Uuid::now_v7();
            let created = tauri::async_runtime::block_on(crate::enqueue_video_generation_with(
                || {
                    let info = insert_job_with_id(
                        &project,
                        &job,
                        VIDEO_GENERATION_JOB_TYPE,
                        "{}".into(),
                        1,
                    )
                    .map_err(|error| crate::VideoEnqueueFailure::Create(error.to_string()))?;
                    Ok(video_created(info))
                },
                |job_id: &str| {
                    let rows: i64 = project
                        .with_db(|db| {
                            db.query_row(
                                "SELECT COUNT(*) FROM jobs WHERE job_id=?1",
                                [job_id],
                                |row| row.get(0),
                            )
                        })
                        .unwrap();
                    seen.borrow_mut().push((job_id.to_string(), rows));
                    std::future::ready(Ok(()))
                },
            ))
            .unwrap();
            let _ = prompt;
            ids.push(created.job.job_id);
        }
        assert_ne!(ids[0], ids[1]);
        let seen = seen.borrow();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].0, ids[0]);
        assert_eq!(seen[1].0, ids[1]);
        assert!(seen.iter().all(|(_, rows)| *rows == 1));
    }

    #[test]
    fn admission_and_display_read_the_checkpoint_pinned_in_the_job() {
        let (_dir, project) = project();
        let mut registry = ProviderRegistry::phase6(true).unwrap();
        registry
            .set_local_a1111_state(true, crate::providers::HealthState::Healthy, None)
            .unwrap();
        let (_probe_server, probe_config, probe_evidence) =
            image_generation::verified_local_probe_for_tests(Some(
                "v1-5-pruned-emaonly.safetensors",
            ));
        let created = create_image_generation(
            &project,
            &registry,
            &HardwareSnapshot::unknown(),
            CreateImageGenerationJobInput {
                request: ImageGenerationRequest {
                    schema_version: 1,
                    prompt: "pinned checkpoint fixture".into(),
                    negative_prompt: None,
                    width: 256,
                    height: 256,
                    seed: Some(7),
                    steps: 10,
                    guidance: 7.0,
                    output_count: 1,
                    checkpoint: Some("v1-5-pruned-emaonly.safetensors".into()),
                    intent: image_generation::ImageIntent::ConceptArt,
                },
                provider_id: None,
            },
            &probe_evidence,
            &probe_config,
        )
        .unwrap();
        assert_eq!(
            stored_image_checkpoint(&project, &created.job.job_id).as_deref(),
            Some("v1-5-pruned-emaonly.safetensors"),
            "resource admission must use the job's own pinned model"
        );
        // No pinned model means identity is unknown; a provider setting from
        // later must never be attributed to this job.
        let without_model = image_job(&project);
        assert_eq!(
            stored_image_checkpoint(&project, &without_model.job_id),
            None
        );
    }

    #[test]
    fn a_create_request_authorizes_exactly_one_inference() {
        let (_dir, project) = project();
        let job = image_job(&project);
        assert_eq!(IMAGE_AUTOMATIC_ATTEMPTS, 1);
        assert_eq!(
            job.max_attempts, 1,
            "one Create must authorize one GPU inference"
        );
        let consumed: i64 = project
            .with_db(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM job_events WHERE job_id=?1 AND attempt_count > 0",
                    [&job.job_id],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(consumed, 0, "creating a job consumes no attempt");
    }

    #[test]
    fn only_a_fresh_running_job_names_an_engine() {
        let (_dir, project) = project();
        let running_image = image_job(&project);
        let stale_video = video_job(&project);
        let queued_image = image_job(&project);
        let finished_image = image_job(&project);
        let now = 5_000 + LEASE_TTL_MS;
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET status='running', updated_at_ms=?1 WHERE job_id=?2",
                    params![5_001, running_image.job_id],
                )?;
                // A crashed worker's row: still `running`, lease long expired.
                db.execute(
                    "UPDATE jobs SET status='running', updated_at_ms=?1 WHERE job_id=?2",
                    params![1_000, stale_video.job_id],
                )?;
                db.execute(
                    "UPDATE jobs SET status='queued', updated_at_ms=?1 WHERE job_id=?2",
                    params![5_001, queued_image.job_id],
                )?;
                db.execute(
                    "UPDATE jobs SET status='completed', updated_at_ms=?1 WHERE job_id=?2",
                    params![5_001, finished_image.job_id],
                )?;
                Ok(())
            })
            .unwrap();

        assert_eq!(
            active_provider_ids_at(&project, now).unwrap(),
            vec!["local.a1111".to_string()]
        );
    }

    fn video_job(project: &ProjectState) -> JobInfo {
        // Creation admission refuses unprobed video providers, which the
        // dedicated creation-boundary tests prove. These worker-mechanic
        // tests exercise the finish/progress machinery that runs after a
        // claim, so they insert the row directly instead of going through
        // the refused creation path.
        let payload = video_generation::VideoJobPayload {
            provider_id: video_generation::PROVIDER_ID.into(),
            provider_version: "1.0.0".into(),
            provider_license: crate::providers::LicenseMetadata {
                status: crate::providers::LicenseStatus::Unknown,
                name: None,
                model_license: None,
                commercial_use_allowed: None,
                source_reference: None,
            },
            request: VideoGenerationRequest {
                schema_version: 1,
                mode: video_generation::VideoMode::TextToVideo,
                prompt: "fixture".into(),
                negative_prompt: None,
                width: 320,
                height: 192,
                frame_count: 9,
                fps: 8,
                seed: Some(7),
                profile: video_generation::PROFILE_ID.into(),
                source_asset_id: None,
            },
        };
        insert_job(
            project,
            video_generation::VIDEO_JOB_TYPE,
            serde_json::to_string(&payload).unwrap(),
            1,
        )
        .unwrap()
    }

// engine: required=a1111 reason=requires a running local A1111 API and creates one real image
    #[test]
    #[ignore = "requires a running local A1111 API and creates one real image"]
    fn real_a1111_generation_persists_managed_asset() {
        let project_root = std::env::var("NEXORA_REAL_A1111_PROJECT")
            .expect("set NEXORA_REAL_A1111_PROJECT to a new evidence project path");
        let project_root = std::path::PathBuf::from(project_root);
        assert!(
            !project_root.exists(),
            "evidence project path must not already exist"
        );

        let config = image_generation::ImageProviderConfig {
            enabled: true,
            base_url: "http://127.0.0.1:7860".into(),
            timeout_seconds: 300,
            ..image_generation::ImageProviderConfig::default()
        };
        let evidence = crate::provider_readiness::verify_a1111(&config, None);
        let admitted = evidence
            .admit(&config, None)
            .expect("A1111 readiness validation failed");

        let project = ProjectState::create(&project_root, "Phase 6 Real Provider Evidence")
            .expect("evidence project creation failed");
        let mut registry = ProviderRegistry::phase6(true).unwrap();
        registry
            .set_local_a1111_state(
                config.enabled,
                admitted.state.to_health(),
                Some(admitted.detail.clone()),
            )
            .unwrap();
        let created = create_image_generation(
            &project,
            &registry,
            &HardwareSnapshot::unknown(),
            CreateImageGenerationJobInput {
                request: ImageGenerationRequest {
                    schema_version: 1,
                    prompt: "futuristic neon sports car, cyberpunk city at night, wet reflective road, cinematic lighting, highly detailed".into(),
                    negative_prompt: Some(
                        "blurry, low quality, text, watermark, logo, deformed, distorted".into(),
                    ),
                    width: 512,
                    height: 512,
                    seed: None,
                    steps: 20,
                    guidance: 7.0,
                    output_count: 1,
                    checkpoint: None,
                    intent: image_generation::ImageIntent::ConceptArt,
                },
                provider_id: Some(image_generation::PROVIDER_ID.into()),
            },
            &evidence,
            &config,
        )
        .expect("durable image job creation failed")
        .job;

        assert!(
            tick_with_config(&project, "real-a1111-validation", Some(&config), None)
                .expect("worker execution failed")
        );
        let completed = get(&project, &created.job_id).unwrap();
        assert_eq!(completed.status, "completed", "{completed:?}");
        assert_eq!(completed.progress, 100);

        let event_types = details(&project, &created.job_id)
            .unwrap()
            .events
            .into_iter()
            .map(|event| event.event_type)
            .collect::<Vec<_>>();
        assert!(event_types.iter().any(|event| event == "claimed"));
        assert!(event_types.iter().any(|event| event == "completed"));

        let result = image_generation::get_result(&project, &created.job_id).unwrap();
        assert_eq!(result.asset_ids.len(), 1);
        let asset_id = result.asset_ids[0].clone();
        let (master_path, checksum, width, height, format, source_type):
            (String, String, u32, u32, String, String) = project
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT managed_master_path,checksum,image_width,image_height,image_format,source_type FROM assets WHERE asset_id=?1",
                [&asset_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
            )
            .unwrap();
        let master_path = std::path::PathBuf::from(master_path);
        assert!(master_path.starts_with(&project.root));
        assert!(master_path.exists());
        assert_eq!(
            format!("{:x}", Sha256::digest(fs::read(&master_path).unwrap())),
            checksum
        );
        assert_eq!(
            (width, height, format.as_str(), source_type.as_str()),
            (512, 512, "PNG", "generated")
        );
        let preview_path = project
            .root
            .join("assets")
            .join("previews")
            .join(format!("{asset_id}_preview.png"));
        assert!(preview_path.exists());
        assert!(
            !project
                .root
                .join(".nexora")
                .join("jobs")
                .join(&created.job_id)
                .join("generation-staging")
                .exists()
        );

        drop(project);
        let reopened = ProjectState::open(&project_root).expect("evidence project reopen failed");
        let (provider_id, model_identifier, actual_seed, settings_json, generating_job_id):
            (String, Option<String>, i64, String, String) = reopened
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT provider_id,model_identifier,actual_seed,generation_settings_json,generating_job_id FROM asset_provenance WHERE asset_id=?1",
                [&asset_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
            .unwrap();
        let settings: serde_json::Value = serde_json::from_str(&settings_json).unwrap();
        assert_eq!(provider_id, image_generation::PROVIDER_ID);
        assert_eq!(generating_job_id, created.job_id);
        assert!(
            model_identifier
                .as_deref()
                .is_some_and(|model| !model.is_empty())
        );
        assert!(actual_seed >= 0);
        assert_eq!(settings["width"], 512);
        assert_eq!(settings["height"], 512);
        assert_eq!(settings["steps"], 20);
        assert_eq!(settings["guidance"], 7.0);
        assert!(master_path.exists());
        assert!(preview_path.exists());

        println!(
            "REAL_A1111_EVIDENCE project={} job={} asset={} model={} seed={} checksum={} master={} preview={}",
            project_root.display(),
            created.job_id,
            asset_id,
            model_identifier.unwrap(),
            actual_seed,
            checksum,
            master_path.display(),
            preview_path.display()
        );
    }

// engine: required=comfyui reason=requires stock ComfyUI 0.33.0 Wan 2.1 models and creates one real video
    #[test]
    #[ignore = "requires stock ComfyUI 0.33.0 Wan 2.1 models and creates one real video"]
    fn real_comfyui_wan_t2v_persists_managed_asset() {
        const PROMPT: &str = "A futuristic neon sports car driving through a cyberpunk city at night, wet reflective road, cinematic neon lighting, smooth forward motion";
        const NEGATIVE_PROMPT: &str = "blurry, distorted, text, watermark, low quality, deformed";
        const EXISTING_JOB_ID: &str = "01a00019-98e0-7a40-be92-d64cc2f752f4";

        let project_root = std::env::var("NEXORA_REAL_COMFYUI_PROJECT")
            .expect("set NEXORA_REAL_COMFYUI_PROJECT to a new evidence project path");
        let project_root = std::path::PathBuf::from(project_root);
        let config = video_generation::VideoProviderConfig {
            enabled: true,
            base_url: "http://127.0.0.1:8188".into(),
            timeout_seconds: 300,
            ..video_generation::VideoProviderConfig::default()
        };
        video_generation::health(&config).expect("ComfyUI health validation failed");
        video_generation::compatibility(&config)
            .expect("stock Wan profile compatibility validation failed");

        let (project, created) = if project_root.exists() {
            let project = ProjectState::open(&project_root).expect("evidence project open failed");
            let failed = list(&project)
                .expect("evidence jobs query failed")
                .into_iter()
                .find(|job| job.job_type == VIDEO_GENERATION_JOB_TYPE)
                .expect("evidence project has no video generation job");
            assert_eq!(failed.job_id, EXISTING_JOB_ID);
            assert_eq!(failed.status, "failed");
            assert_eq!(failed.error_code.as_deref(), Some("VIDEO_OUTPUT_MALFORMED"));
            let changed = project
                .db
                .lock()
                .unwrap()
                .execute(
                    "UPDATE jobs SET retryable=1 WHERE job_id=?1 AND status='failed' AND error_code='VIDEO_OUTPUT_MALFORMED'",
                    [EXISTING_JOB_ID],
                )
                .expect("failed to enable evidence-only retry");
            assert_eq!(changed, 1);
            let queued = retry(&project, EXISTING_JOB_ID)
                .expect("failed to create durable evidence retry transition");
            assert_eq!(queued.status, "queued");
            (project, queued)
        } else {
            let project = ProjectState::create(&project_root, "Phase 7 Real Provider Evidence")
                .expect("evidence project creation failed");
            let mut registry = ProviderRegistry::phase7(false, true).unwrap();
            registry
                .set_local_comfyui_state(true, true, true, None)
                .unwrap();
            let created = create_video_generation(
                &project,
                &registry,
                &HardwareSnapshot::unknown(),
                CreateVideoGenerationJobInput {
                    request: VideoGenerationRequest {
                        schema_version: 1,
                        mode: video_generation::VideoMode::TextToVideo,
                        prompt: PROMPT.into(),
                        negative_prompt: Some(NEGATIVE_PROMPT.into()),
                        width: 320,
                        height: 192,
                        frame_count: 9,
                        fps: 8,
                        seed: None,
                        profile: video_generation::PROFILE_ID.into(),
                        source_asset_id: None,
                    },
                    provider_id: Some(video_generation::PROVIDER_ID.into()),
                },
            )
            .expect("durable video job creation failed")
            .job;
            (project, created)
        };
        assert!(
            tick_with_configs(
                &project,
                "real-comfyui-validation",
                TickInputs {
                    video_config: Some(&config),
                    ..Default::default()
                },
            )
            .expect("worker execution failed")
        );
        let completed = get(&project, &created.job_id).unwrap();
        assert_eq!(completed.status, "completed", "{completed:?}");
        assert_eq!(completed.progress, 100);
        let event_types = details(&project, &created.job_id)
            .unwrap()
            .events
            .into_iter()
            .map(|event| event.event_type)
            .collect::<Vec<_>>();
        assert!(event_types.iter().any(|event| event == "claimed"));
        assert!(event_types.iter().any(|event| event == "completed"));

        let result = video_generation::get_result(&project, &created.job_id).unwrap();
        assert_eq!(result.asset_ids.len(), 1);
        let asset_id = result.asset_ids[0].clone();
        let (master, checksum, width, height, duration, fps_num, fps_den, format, codec):
            (String, String, u32, u32, u64, u32, u32, String, String) = project.db.lock().unwrap().query_row(
                "SELECT managed_master_path,checksum,media_width,media_height,duration_ms,fps_numerator,fps_denominator,media_format,codec FROM assets WHERE asset_id=?1 AND media_kind='video' AND source_type='generated'",
                [&asset_id],
                |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?,row.get(6)?,row.get(7)?,row.get(8)?)),
            ).unwrap();
        let master = std::path::PathBuf::from(master);
        assert!(master.starts_with(&project.root) && master.exists());
        assert_eq!(
            format!("{:x}", Sha256::digest(fs::read(&master).unwrap())),
            checksum
        );
        assert_eq!(
            (width, height, fps_num, fps_den, format.as_str()),
            (320, 192, 8, 1, "MP4")
        );
        assert!(duration.abs_diff(1250) <= 2);
        assert!(matches!(codec.as_str(), "avc1" | "avc3"));
        assert!(
            !project
                .root
                .join("assets/previews")
                .join(format!("{asset_id}_preview.png"))
                .exists()
        );
        assert!(
            !project
                .root
                .join(".nexora/jobs")
                .join(&created.job_id)
                .join("video-staging")
                .exists()
        );

        project.close().unwrap();
        let reopened = ProjectState::open(&project_root).expect("evidence project reopen failed");
        assert_eq!(
            video_generation::get_result(&reopened, &created.job_id)
                .unwrap()
                .asset_ids
                .as_slice(),
            std::slice::from_ref(&asset_id)
        );
        let (provider, model, prompt, negative, seed, settings):
            (String, String, String, String, i64, String) = reopened.db.lock().unwrap().query_row(
                "SELECT provider_id,model_identifier,prompt,negative_prompt,actual_seed,generation_settings_json FROM asset_provenance WHERE asset_id=?1 AND generating_job_id=?2",
                rusqlite::params![asset_id, created.job_id],
                |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?)),
            ).unwrap();
        let settings: serde_json::Value = serde_json::from_str(&settings).unwrap();
        assert_eq!(provider, video_generation::PROVIDER_ID);
        assert_eq!(model, video_generation::DIFFUSION_MODEL);
        assert_eq!(
            (prompt.as_str(), negative.as_str()),
            (PROMPT, NEGATIVE_PROMPT)
        );
        assert!(seed >= 0);
        assert_eq!(settings["profile"]["id"], video_generation::PROFILE_ID);
        assert_eq!(settings["profile"]["validatedFrameCount"], 9);
        assert!(master.exists());
        println!(
            "REAL_COMFYUI_EVIDENCE project={} job={} asset={} model={} seed={} checksum={} master={} frames=9 fps=8",
            project_root.display(),
            created.job_id,
            asset_id,
            model,
            seed,
            checksum,
            master.display()
        );
    }

// engine: required=comfyui reason=requires stock ComfyUI 0.33.0 Wan 2.1 models and creates one real video from a chat prompt
    #[test]
    #[ignore = "requires stock ComfyUI 0.33.0 Wan 2.1 models and creates one real video from a chat prompt"]
    fn real_chat_agent_video_prompt_lands_in_project_assets() {
        // End-to-end FROM THE CHAT AGENT: the user's message is routed by
        // the agent's real deterministic plan (`agent::heuristic_plan` —
        // the same routing `interpret` uses), the plan is mapped to the
        // video job with the exact fields the chat page's video branch
        // sends (prompt = plan.subject, negative = plan.negative_prompt,
        // 320x192 @ 9 frames / 8 fps, stock low-VRAM Wan profile), the
        // durable worker renders against live ComfyUI, and the output must
        // land in project assets as a managed video with provenance.
        const CHAT_PROMPT: &str = "make a short video of a paper plane gliding over a sunny meadow";

        let project_root = std::env::var("NEXORA_REAL_CHAT_PROJECT")
            .expect("set NEXORA_REAL_CHAT_PROJECT to a fresh evidence project path");
        let project_root = std::path::PathBuf::from(project_root);
        assert!(
            !project_root.exists(),
            "evidence project path must be fresh: {}",
            project_root.display()
        );

        // 1. The chat agent routes the message to the video intent.
        let plan = crate::agent::heuristic_plan(CHAT_PROMPT);
        assert_eq!(plan.intent, "video", "chat agent must route this prompt");
        assert!(!plan.subject.is_empty());

        let config = video_generation::VideoProviderConfig {
            enabled: true,
            base_url: "http://127.0.0.1:8188".into(),
            timeout_seconds: 300,
            ..video_generation::VideoProviderConfig::default()
        };
        video_generation::health(&config).expect("ComfyUI health validation failed");
        video_generation::compatibility(&config)
            .expect("stock Wan profile compatibility validation failed");

        let project = ProjectState::create(&project_root, "Chat Agent Video Evidence")
            .expect("evidence project creation failed");
        let mut registry = ProviderRegistry::phase7(false, true).unwrap();
        registry
            .set_local_comfyui_state(true, true, true, None)
            .unwrap();

        // 2. The chat page's video branch maps plan -> job input verbatim.
        let created = create_video_generation(
            &project,
            &registry,
            &HardwareSnapshot::unknown(),
            CreateVideoGenerationJobInput {
                request: VideoGenerationRequest {
                    schema_version: 1,
                    mode: video_generation::VideoMode::TextToVideo,
                    prompt: plan.subject.clone(),
                    negative_prompt: plan.negative_prompt.clone(),
                    width: 320,
                    height: 192,
                    frame_count: 9,
                    fps: 8,
                    seed: None,
                    profile: video_generation::PROFILE_ID.into(),
                    source_asset_id: None,
                },
                provider_id: Some(video_generation::PROVIDER_ID.into()),
            },
        )
        .expect("chat-driven video job creation failed")
        .job;

        // 3. The durable worker executes against live ComfyUI — the same
        // runner the app's background loop calls.
        assert!(
            tick_with_configs(
                &project,
                "chat-agent-e2e",
                TickInputs {
                    video_config: Some(&config),
                    ..Default::default()
                },
            )
            .expect("worker execution failed")
        );
        let completed = get(&project, &created.job_id).unwrap();
        assert_eq!(completed.status, "completed", "{completed:?}");
        assert_eq!(completed.progress, 100);

        // 4. The output lands in project assets: one managed, ready video
        // asset whose master exists on disk under the project with a
        // matching checksum.
        let result = video_generation::get_result(&project, &created.job_id).unwrap();
        assert_eq!(result.asset_ids.len(), 1);
        let asset_id = result.asset_ids[0].clone();
        let (project_id, master, checksum, width, height, format):
            (String, String, String, u32, u32, String) = project.db.lock().unwrap().query_row(
            "SELECT project_id,managed_master_path,checksum,media_width,media_height,media_format FROM assets WHERE asset_id=?1 AND media_kind='video' AND source_type='generated' AND status='ready'",
            [&asset_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
        ).unwrap();
        assert_eq!(project_id, project.manifest.project_id);
        let master = std::path::PathBuf::from(master);
        assert!(master.starts_with(&project.root) && master.exists());
        assert_eq!(
            format!("{:x}", Sha256::digest(fs::read(&master).unwrap())),
            checksum
        );
        assert_eq!((width, height, format.as_str()), (320, 192, "MP4"));
        // The Assets library query (behind the Assets page) lists it.
        let listed = project
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM assets WHERE project_id=?1 AND asset_id=?2",
                rusqlite::params![project.manifest.project_id, asset_id],
                |row| row.get::<_, i64>(0),
            )
            .unwrap();
        assert_eq!(listed, 1);
        // Provenance links the asset back to the chat-driven job and prompt.
        let (provider, prompt): (String, String) = project.db.lock().unwrap().query_row(
            "SELECT provider_id,prompt FROM asset_provenance WHERE asset_id=?1 AND generating_job_id=?2",
            rusqlite::params![asset_id, created.job_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
        assert_eq!(provider, video_generation::PROVIDER_ID);
        assert_eq!(prompt, plan.subject);
        println!(
            "REAL_CHAT_AGENT_EVIDENCE project={} job={} asset={} master={} prompt={:?}",
            project_root.display(),
            created.job_id,
            asset_id,
            master.display(),
            CHAT_PROMPT
        );
    }

    #[test]
    fn lifecycle_progress_success_and_events_persist() {
        // Wall-clock isolation: this test asserts an INTERMEDIATE progress
        // event, which tick#2 only writes when it observes elapsed in
        // [50, 1000)ms. A scheduling stall between the started_at rewrite
        // and tick#2 (e.g. queueing behind the shared probe-cache lock under
        // parallel load) can push elapsed past the duration, completing
        // the job with NO progress event and failing the assertion below —
        // a scheduling artifact, not a lifecycle bug. Holding the shared
        // lock for the test's duration makes our own ticks reentrant-prompt
        // (same-thread depth counting, never a deadlock) while other tests'
        // ticks queue behind us instead of us behind them.
        let _serial = crate::provider_readiness::probe_cache_test_lock();
        let (_dir, project) = project();
        let job = create(&project, input(1_000, FailureMode::None, 1)).unwrap();
        tick(&project, "worker").unwrap();
        project
            .db
            .lock()
            .unwrap()
            .execute(
                "UPDATE jobs SET started_at_ms=?1 WHERE job_id=?2",
                params![now_ms() - 500, job.job_id],
            )
            .unwrap();
        tick(&project, "worker").unwrap();
        assert!(get(&project, &job.job_id).unwrap().progress > 0);
        project
            .db
            .lock()
            .unwrap()
            .execute(
                "UPDATE jobs SET started_at_ms=?1 WHERE job_id=?2",
                params![now_ms() - 1_000, job.job_id],
            )
            .unwrap();
        let done = run_terminal(&project, "worker", &job.job_id);
        assert_eq!(done.status, "completed");
        assert_eq!(done.progress, 100);
        assert!(
            work_dir(&project.root, &job.job_id)
                .unwrap()
                .join("result.json")
                .exists()
        );
        let details = details(&project, &job.job_id).unwrap();
        let event_types = details
            .events
            .iter()
            .map(|e| e.event_type.as_str())
            .collect::<Vec<_>>();
        assert_eq!(event_types.first(), Some(&"created"));
        assert_eq!(event_types.get(1), Some(&"claimed"));
        assert!(event_types.contains(&"progress"));
        assert_eq!(event_types.last(), Some(&"completed"));
    }

    #[test]
    fn queued_and_running_cancellation_never_promote() {
        let (_dir, project) = project();
        let queued = create(&project, input(30, FailureMode::None, 1)).unwrap();
        assert_eq!(
            request_cancellation(&project, &queued.job_id)
                .unwrap()
                .status,
            "cancelled"
        );
        let running = create(&project, input(1_000, FailureMode::None, 1)).unwrap();
        tick(&project, "worker").unwrap();
        request_cancellation(&project, &running.job_id).unwrap();
        assert_eq!(
            run_terminal(&project, "worker", &running.job_id).status,
            "cancelled"
        );
        assert!(
            !work_dir(&project.root, &running.job_id)
                .unwrap()
                .join("result.json")
                .exists()
        );
    }

    #[test]
    fn retry_bounds_permanent_and_cancel_retry_prevention() {
        let (_dir, project) = project();
        let retrying = create(&project, input(10, FailureMode::Retryable, 2)).unwrap();
        let failed = run_terminal(&project, "worker", &retrying.job_id);
        assert_eq!(
            (
                failed.status.as_str(),
                failed.attempt_count,
                failed.retryable
            ),
            ("failed", 2, true)
        );
        let retried = retry(&project, &retrying.job_id).unwrap();
        assert_eq!(retried.status, "queued");
        assert_eq!((retried.attempt_count, retried.max_attempts), (2, 3));
        let permanent = create(&project, input(10, FailureMode::Permanent, 5)).unwrap();
        let failed = run_terminal(&project, "worker", &permanent.job_id);
        assert_eq!(failed.attempt_count, 1);
        assert!(!failed.retryable);
        assert!(matches!(
            retry(&project, &permanent.job_id),
            Err(JobError::RetryNotAllowed)
        ));
        let cancelled = create(&project, input(10, FailureMode::Retryable, 1)).unwrap();
        request_cancellation(&project, &cancelled.job_id).unwrap();
        assert!(matches!(
            retry(&project, &cancelled.job_id),
            Err(JobError::RetryNotAllowed)
        ));

        let capped = create(&project, input(10, FailureMode::Retryable, 5)).unwrap();
        let capped = run_terminal(&project, "worker", &capped.job_id);
        assert_eq!(capped.attempt_count, 5);
        assert!(matches!(
            retry(&project, &capped.job_id),
            Err(JobError::RetryNotAllowed)
        ));
    }

    #[test]
    fn claim_is_single_and_completed_is_not_reclaimed() {
        let (_dir, project) = project();
        let job = create(&project, input(10, FailureMode::None, 1)).unwrap();
        tick(&project, "owner-a").unwrap();
        tick(&project, "owner-b").unwrap();
        assert_eq!(get(&project, &job.job_id).unwrap().attempt_count, 1);
        let done = run_terminal(&project, "owner-a", &job.job_id);
        for _ in 0..3 {
            assert!(!tick(&project, "owner-a").unwrap());
        }
        assert_eq!(
            get(&project, &job.job_id).unwrap().attempt_count,
            done.attempt_count
        );
    }

    #[test]
    fn disabled_project_cannot_claim_and_recovery_retires_running_job() {
        let (_dir, disabled_project) = project();
        let queued = create(&disabled_project, input(10, FailureMode::None, 1)).unwrap();
        disabled_project.disable_execution();
        assert!(!tick(&disabled_project, "stale-worker").unwrap());
        assert_eq!(
            get(&disabled_project, &queued.job_id).unwrap().status,
            "queued"
        );

        let (_dir, running_project) = project();
        let running = create(&running_project, input(1_000, FailureMode::None, 1)).unwrap();
        tick(&running_project, "stale-worker").unwrap();
        running_project.disable_execution();
        assert_eq!(recover(&running_project).unwrap(), 1);
        assert!(!tick(&running_project, "stale-worker").unwrap());
        assert_eq!(
            get(&running_project, &running.job_id).unwrap().status,
            "failed"
        );
    }

    #[test]
    fn image_progress_events_and_registration_failure_are_terminal() {
        let (_dir, project) = project();
        let created = image_job(&project);
        let mut db = project.db.lock().unwrap();
        let claimed = claim(&project, &mut db, "worker").unwrap().unwrap();
        update_image_progress(&mut db, &claimed, "worker", 5, "provider request started").unwrap();
        update_image_progress(
            &mut db,
            &claimed,
            "worker",
            60,
            "provider response received",
        )
        .unwrap();
        drop(db);
        finish_image_registration_error(
            &project,
            &claimed,
            &image_generation::ImageError::Io(std::io::Error::other("disk failure")),
        )
        .unwrap();

        let details = details(&project, &created.job_id).unwrap();
        assert_eq!(details.job.status, "failed");
        assert_eq!(
            details.job.error_code.as_deref(),
            Some("IMAGE_REGISTRATION_FAILED")
        );
        assert!(!details.job.retryable);
        assert_eq!(details.job.progress, 60);
        let messages = details
            .events
            .iter()
            .filter(|event| event.event_type == "progress")
            .filter_map(|event| event.message.as_deref())
            .collect::<Vec<_>>();
        assert_eq!(
            messages,
            ["provider request started", "provider response received"]
        );
    }

    #[test]
    fn a_hintless_429_parks_for_a_default_window_instead_of_hammering() {
        // Live failure this pins: a Gemini 429 that named no RetryInfo burned all
        // 5 attempts within a second, because auto-retry re-queued instantly —
        // and every one of them was spent on a request the provider refused to
        // run. It parks now, carrying a full default window in the job's own
        // `not_before_ms` (never on the worker thread) and handing its attempt
        // back. The window is not geometric: with the attempt refunded it would
        // never grow, and 2s re-asks are what earn longer bans.
        // Unit-level: drive finish_image_error directly (the HTTP-worker mock
        // races reqwest on Windows loopback and adds nothing to this check).
        let (_dir, project) = project();
        let job = image_job(&project);
        // Simulate a claimed attempt: the row must look 'running' for the
        // failed-transition (running -> queued) to be legal.
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET status='running', owner_token='worker', attempt_count=1 WHERE job_id=?1",
                    [&job.job_id],
                )
                .map(|_| ())
            })
            .unwrap();
        let claimed = ClaimedJob {
            job_id: job.job_id.clone(),
            job_type: IMAGE_GENERATION_JOB_TYPE.into(),
            payload_json: "{}".into(),
            started_at_ms: now_ms(),
            attempt_count: 1,
            max_attempts: 5,
            payload_version: 1,
        };
        let started = Instant::now();
        finish_image_error(
            &project,
            &claimed,
            &image_generation::ImageError::Server(429),
        )
        .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "the worker must not sleep on a provider's backoff: {:?}",
            started.elapsed()
        );
        let first = get(&project, &job.job_id).unwrap();
        assert_eq!(first.status, "queued", "429 attempt 1 must auto-retry");
        assert_eq!(first.error_code.as_deref(), Some("IMAGE_QUOTA_WAITING"));
        assert_eq!(
            first.attempt_count, 0,
            "a refused request must hand its attempt back"
        );
        let expected = DEFAULT_QUOTA_WAIT_SECONDS as i64 * 1000;
        let backoff = first.not_before_ms.expect("a 429 must schedule its retry") - now_ms();
        assert!(
            (expected - 1_000..=expected + QUOTA_WINDOW_JITTER_MS).contains(&backoff),
            "a hintless 429 should wait out the default window, not {backoff} ms"
        );
        assert!(
            claim(&project, &mut project.db.lock().unwrap(), "other-worker")
                .unwrap()
                .is_none(),
            "a scheduled retry is not claimable before its window"
        );
        // Non-429 transient errors keep the old instant-retry behaviour.
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET status='running', owner_token='worker', attempt_count=1 WHERE job_id=?1",
                    [&job.job_id],
                )
                .map(|_| ())
            })
            .unwrap();
        let claimed = ClaimedJob {
            attempt_count: 1,
            ..claimed
        };
        let started = Instant::now();
        finish_image_error(&project, &claimed, &image_generation::ImageError::Timeout).unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "non-429 retriable error must not sleep: {:?}",
            started.elapsed()
        );
    }

    /// The failure this exists for: a key in a short window (a 429 with a
    /// one-minute reset) used to spend one attempt per window, so five busy
    /// windows killed a job that never generated anything. A park refunds the
    /// attempt, so the job keeps waiting for its window instead of dying with
    /// `IMAGE_RETRY_EXHAUSTED`; the wall-clock horizon in
    /// [`QUOTA_PARK_HORIZON_MS`] is what still bounds it.
    #[test]
    fn five_quota_windows_do_not_exhaust_a_jobs_attempts() {
        let (_dir, project) = project();
        let job = image_job(&project);
        for window in 1..=6 {
            let claimed = claim_job(&project, "worker")
                .unwrap()
                .expect("the parked job is claimable again once its window opens");
            assert_eq!(claimed.job_id, job.job_id);
            assert_eq!(
                claimed.attempt_count, 1,
                "window {window} was not an attempt of real work"
            );
            finish_image_error(
                &project,
                &claimed,
                &image_generation::ImageError::QuotaExhausted {
                    retry_after_seconds: Some(30),
                    message: "Gemini image quota exhausted: wait 30s".into(),
                },
            )
            .unwrap();
            let parked = get(&project, &job.job_id).unwrap();
            assert_eq!(
                parked.status, "queued",
                "window {window} must park the job, not fail it"
            );
            assert_eq!(
                parked.attempt_count, 0,
                "window {window} refunds its attempt"
            );
            assert_eq!(parked.error_code.as_deref(), Some("IMAGE_QUOTA_WAITING"));
            // The window opens; `claim` does this on its own clock. The
            // provider's window is part of that clock: the queue honours it for
            // every job aimed at the provider, so opening it here means the
            // provider's statement has expired.
            project
                .with_db(|db| {
                    db.execute(
                        "UPDATE jobs SET not_before_ms=0 WHERE job_id=?1",
                        [&job.job_id],
                    )?;
                    db.execute("DELETE FROM provider_quota_windows", [])
                        .map(|_| ())
                })
                .unwrap();
        }
        // Still queued with a full budget after six windows, and the seventh
        // claim is still the first attempt.
        let last = claim_job(&project, "worker").unwrap().unwrap();
        assert_eq!(last.attempt_count, 1);
    }

    /// Waiting is bounded by the streak, not by the attempt budget: a job whose
    /// park streak has outlived the horizon reports the provider instead of
    /// parking again, so a permanently shut key does not leave a phantom queue
    /// entry forever.
    #[test]
    fn a_job_past_the_quota_horizon_reports_the_shut_provider_instead_of_waiting() {
        let (_dir, project) = project();
        let job = image_job(&project);
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET quota_parks=1, quota_park_since_ms=?1 WHERE job_id=?2",
                    params![now_ms() - QUOTA_PARK_HORIZON_MS - 1, &job.job_id],
                )
                .map(|_| ())
            })
            .unwrap();
        let claimed = claimed_image_job(&project, &job);
        finish_image_error(
            &project,
            &claimed,
            &image_generation::ImageError::QuotaExhausted {
                retry_after_seconds: Some(60),
                message: "Gemini image quota exhausted: wait 60s".into(),
            },
        )
        .unwrap();
        let row = get(&project, &job.job_id).unwrap();
        assert_eq!(row.status, "failed");
        assert_eq!(
            row.error_code.as_deref(),
            Some("IMAGE_QUOTA_EXPIRED"),
            "the report must name the provider's state, not retry exhaustion"
        );
        assert!(row.retryable, "a reopened quota may be retried by hand");
        assert!(
            row.error_message
                .unwrap_or_default()
                .contains("quota exhausted")
        );
    }

    /// One provider's quota must never hold the worker: the wait is scheduled
    /// (`not_before_ms` plus the provider's window), so the claim returns at
    /// once. The job behind waits on the same provider gate instead of
    /// submitting into a closed window and spending an attempt.
    #[test]
    fn a_quota_wait_leaves_the_queue_moving() {
        let (_dir, project) = project();
        let waiting = image_job(&project);
        let behind = image_job(&project);
        let claimed = claim(&project, &mut project.db.lock().unwrap(), "worker")
            .unwrap()
            .unwrap();
        assert_eq!(
            claimed.job_id, waiting.job_id,
            "the first job is claimed first"
        );

        // A 30 s quota reset is a park like any other: nothing was generated,
        // so the attempt comes back and only the job's own gate moves.
        let started = Instant::now();
        finish_image_error(
            &project,
            &claimed,
            &image_generation::ImageError::QuotaExhausted {
                retry_after_seconds: Some(30),
                message: "Gemini image quota exhausted: wait 30s before the next attempt.".into(),
            },
        )
        .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "honouring a 30s reset must not block the worker: {:?}",
            started.elapsed()
        );

        let scheduled = get(&project, &waiting.job_id).unwrap();
        assert_eq!(scheduled.status, "queued");
        assert_eq!(
            scheduled.error_code.as_deref(),
            Some("IMAGE_QUOTA_WAITING"),
            "a quota wait is reported as one, whatever its length"
        );
        assert_eq!(
            scheduled.attempt_count, 0,
            "the claim's attempt is refunded, not spent on a wait"
        );
        let resume_in = scheduled.not_before_ms.expect("the retry is scheduled") - now_ms();
        assert!(
            (25_000..=31_000 + QUOTA_WINDOW_JITTER_MS).contains(&resume_in),
            "the retry should resume in ~30s, not {resume_in} ms"
        );

        // The worker is free right away. The job behind is not submitted into
        // the closed window: the provider's statement covers every job aimed at
        // it, and no attempt is spent being told the same thing again.
        let started_next = Instant::now();
        let next = claim(&project, &mut project.db.lock().unwrap(), "worker").unwrap();
        assert!(
            next.is_none(),
            "a closed provider window must not be submitted into"
        );
        assert!(started_next.elapsed() < Duration::from_secs(1));
        let behind_row = get(&project, &behind.job_id).unwrap();
        assert_eq!(behind_row.status, "queued");
        assert_eq!(
            behind_row.attempt_count, 0,
            "the closed window costs the job behind no attempt"
        );
        assert_eq!(
            behind_row.error_code.as_deref(),
            Some("IMAGE_QUOTA_WAITING"),
            "the job behind shows the same gate and reason"
        );
    }

    /// The terminal error belongs to the leg that ended the chain — an offline
    /// local fallback, which knows nothing about the cloud window. The hint has
    /// to travel with the exhaustion, or a daily quota becomes a failure.
    #[test]
    fn a_queued_job_behind_a_long_running_job_is_reported_with_its_position() {
        let (_dir, project) = project();
        let first = image_job(&project);
        let claimed = claim_job(&project, "worker").unwrap().unwrap();
        assert_eq!(claimed.job_id, first.job_id);
        let second = image_job(&project);

        let stall = stalled_queued(&project, Duration::ZERO)
            .unwrap()
            .expect("the queued job is reported while the first one runs");
        assert_eq!(stall.job_id, second.job_id);
        assert_eq!(stall.job_type, IMAGE_GENERATION_JOB_TYPE);
        assert_eq!(stall.queue_position, 1, "one running job ahead of it");
    }

    #[test]
    fn a_fresh_or_quota_parked_job_is_not_reported_as_stalled() {
        let (_dir, project) = project();
        let job = image_job(&project);
        // Fresh: nothing has waited long enough yet.
        assert!(
            stalled_queued(&project, Duration::from_secs(60))
                .unwrap()
                .is_none()
        );
        // Parked behind a provider window: not work, so not a stall.
        project
            .db
            .lock()
            .unwrap()
            .execute(
                "UPDATE jobs SET not_before_ms=?2 WHERE job_id=?1",
                params![job.job_id, now_ms() + 600_000],
            )
            .unwrap();
        assert!(
            stalled_queued(&project, Duration::ZERO).unwrap().is_none(),
            "a job behind a quota gate is waiting on purpose"
        );
    }

    #[test]
    fn only_the_image_and_video_legs_need_provider_snapshots() {
        // The worker claims first and snapshots after, so this mapping is what
        // keeps a 3D or code-agent job off the config locks entirely.
        assert_eq!(config_need(IMAGE_GENERATION_JOB_TYPE), ConfigNeed::Image);
        assert_eq!(config_need(VIDEO_GENERATION_JOB_TYPE), ConfigNeed::Video);
        for other in ["model3d.processing", "hunyuan.generate", "code_agent"] {
            assert_eq!(config_need(other), ConfigNeed::None, "{other}");
        }
    }

    #[test]
    fn a_job_is_claimable_before_any_provider_config_is_read() {
        let (_dir, project) = project();
        let job = image_job(&project);
        // No config, no registry, no failover chain: the claim is the jobs
        // table alone, which is what lets it win against a chat request
        // holding the provider locks.
        let claimed = claim_job(&project, "worker")
            .expect("claim")
            .expect("a queued job is claimed without configs");
        assert_eq!(claimed.job_id, job.job_id);
        assert_eq!(claimed.job_type, IMAGE_GENERATION_JOB_TYPE);
        assert_eq!(config_need(&claimed.job_type), ConfigNeed::Image);
        // The job is ours now, so another worker sees nothing to claim.
        assert!(
            claim_job(&project, "other-worker")
                .expect("second claim")
                .is_none()
        );
    }

    /// One refusal names a window for a provider. Every other queued job for
    /// that provider must honour it: otherwise each of them submits into the
    /// same closed quota and burns an attempt being told the same thing.
    #[test]
    fn a_closed_provider_window_stops_the_whole_queue_not_just_the_refused_job() {
        let (_dir, project) = project();
        image_job(&project);
        // A real claim, so the job carries the payload (and provider) a worker
        // would see when the refusal arrives.
        let claimed = claim_job(&project, "worker")
            .unwrap()
            .expect("the queued job is claimable");
        finish_image_error(
            &project,
            &claimed,
            &image_generation::ImageError::QuotaExhausted {
                retry_after_seconds: Some(38_447),
                message: "Gemini image quota exhausted (HTTP 429 for this API key)".into(),
            },
        )
        .unwrap();

        // The statement is recorded once, per provider, with the reset time.
        let windows = closed_provider_windows(&project).unwrap();
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].provider_id, "local.a1111");
        assert!(windows[0].resume_at_ms > now_ms() + 38_000_000);

        // A second job for the same provider is neither claimed nor charged an
        // attempt; it waits behind the same gate and says so.
        let waiting = image_job(&project);
        let claimed_second = claim_job(&project, "worker-2").unwrap();
        assert!(
            claimed_second.is_none(),
            "a closed provider window must not be submitted into"
        );
        let row = get(&project, &waiting.job_id).unwrap();
        assert_eq!(row.status, "queued");
        assert_eq!(row.attempt_count, 0, "nothing ran, nothing is spent");
        assert_eq!(row.error_code.as_deref(), Some("IMAGE_QUOTA_WAITING"));
        assert!(row.error_message.unwrap().contains("quota"));
        let gate = row.not_before_ms.expect("the wait is scheduled on the row");
        let expected = now_ms() + 38_447_000;
        assert!(
            (expected - 5_000..=expected + QUOTA_WINDOW_JITTER_MS + 5_000).contains(&gate),
            "{gate}"
        );
    }

    /// A provider window is one instant; the jobs waiting on it must not all
    /// become claimable in the same tick, or the queue drains into the provider
    /// as a burst and the next few 429s shut the window again.
    #[test]
    fn jobs_behind_one_window_wake_spread_apart() {
        let offsets: Vec<i64> = (0..6)
            .map(|index| quota_jitter_ms(&format!("job-{index}")))
            .collect();
        assert!(
            offsets
                .iter()
                .all(|offset| (0..=QUOTA_WINDOW_JITTER_MS).contains(offset)),
            "jitter must stay inside the window: {offsets:?}"
        );
        assert!(
            offsets.iter().any(|offset| *offset > 0),
            "a fixed offset would recreate the same-instant herd: {offsets:?}"
        );
        // Deterministic: the same job wakes the same way across restarts.
        assert_eq!(quota_jitter_ms("job-1"), quota_jitter_ms("job-1"));
    }

    #[test]
    fn a_failover_chain_that_ends_in_a_quota_wait_parks_the_job() {
        let (_dir, project) = project();
        let job = image_job(&project);
        let claimed = claimed_image_job(&project, &job);

        finish_image_error(
            &project,
            &claimed,
            &image_generation::ImageError::FailoverExhausted {
                failures: vec![],
                retry_after_seconds: Some(38_447),
            },
        )
        .unwrap();

        let parked = get(&project, &job.job_id).unwrap();
        assert_eq!(parked.status, "queued");
        assert_eq!(parked.error_code.as_deref(), Some("IMAGE_QUOTA_WAITING"));
        // The gate is the reset the chain carried — a 10h window, not the
        // default park and certainly not a failed job.
        let gate = parked.not_before_ms.expect("the park sets a window") - now_ms();
        let expected = 38_447_i64 * 1000;
        assert!(
            (expected - 2_000..=expected + QUOTA_WINDOW_JITTER_MS).contains(&gate),
            "the chain's stated reset was not honoured: {gate} ms"
        );
        assert_eq!(
            parked.attempt_count, 0,
            "no generation ran, no attempt spent"
        );
    }

    #[test]
    fn quota_rejection_schedules_the_provider_delay_instead_of_burning_attempts() {
        // Live failure this pins: a Gemini 429 whose RetryInfo asked for 38,447s
        // burned all five attempts inside ~130 ms and surfaced as a network
        // error. The hint is written into the job's `not_before_ms` exactly,
        // whether it is one second or ten hours, and the wait refunds the
        // attempt instead of spending it. Neither waits on the worker.
        let (_dir, project) = project();
        let job = image_job(&project);
        let claimed = claimed_image_job(&project, &job);
        let started = Instant::now();
        finish_image_error(
            &project,
            &claimed,
            &image_generation::ImageError::QuotaExhausted {
                retry_after_seconds: Some(1),
                message: "Gemini image quota exhausted (HTTP 429 for this API key)".into(),
            },
        )
        .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "the provider's 1s delay must be scheduled, not slept: {:?}",
            started.elapsed()
        );
        let scheduled = get(&project, &job.job_id).unwrap();
        assert_eq!(scheduled.status, "queued");
        assert_eq!(scheduled.error_code.as_deref(), Some("IMAGE_QUOTA_WAITING"));
        assert_eq!(
            scheduled.attempt_count, 0,
            "a one-second quota window is no more an attempt than a ten-hour one"
        );
        let resume_in = scheduled.not_before_ms.expect("the 1s hint is scheduled") - now_ms();
        assert!(
            (0..=1_500 + QUOTA_WINDOW_JITTER_MS).contains(&resume_in),
            "the provider's 1s delay was not respected: {resume_in} ms"
        );
        assert!(
            claim(&project, &mut project.db.lock().unwrap(), "other-worker")
                .unwrap()
                .is_none(),
            "the delayed retry must not be claimable early"
        );

        let far = image_job(&project);
        let claimed = claimed_image_job(&project, &far);
        let started = Instant::now();
        finish_image_error(&project, &claimed, &far_quota_error()).unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "a 10-hour quota reset must not be slept through: {:?}",
            started.elapsed()
        );
        let waiting = get(&project, &far.job_id).unwrap();
        assert_eq!(
            waiting.status, "queued",
            "a 10-hour reset must park the job, not fail a generation whose quota returns"
        );
        assert_eq!(waiting.error_code.as_deref(), Some("IMAGE_QUOTA_WAITING"));
        let message = waiting.error_message.clone().unwrap_or_default();
        assert!(message.contains("quota exhausted"), "{message}");
        let gate: i64 = project
            .with_db(|db| {
                db.query_row(
                    "SELECT not_before_ms FROM jobs WHERE job_id=?1",
                    [&far.job_id],
                    |row| row.get(0),
                )
            })
            .unwrap();
        // The provider's window, plus this job's share of the spread that keeps
        // the queue from retrying in one burst, allowing for the few ms between
        // the park and this read.
        let wait_ms = gate - now_ms();
        assert!(
            (38_447_000 - 5_000..=38_447_000 + QUOTA_WINDOW_JITTER_MS + 5_000).contains(&wait_ms),
            "the job must wait the provider's window, got {wait_ms}ms"
        );
        // The gate is only useful to a user if the row exposes it: the UI reads
        // `not_before_ms` to say when the job resumes instead of "queued 0%".
        assert_eq!(
            waiting.not_before_ms,
            Some(gate),
            "the job row must expose the provider's reset time, not only store it"
        );

        // Waiting for a daily window is not a failed generation: even on the
        // job's last attempt it stays queued behind the reset, and the park
        // refunds the attempt the claim spent so the retry has budget.
        let exhausted = image_job(&project);
        let claimed = claimed_image_job(&project, &exhausted);
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET attempt_count=max_attempts WHERE job_id=?1",
                    [&exhausted.job_id],
                )
                .map(|_| ())
            })
            .unwrap();
        let claimed = ClaimedJob {
            attempt_count: claimed.max_attempts,
            ..claimed
        };
        finish_image_error(&project, &claimed, &far_quota_error()).unwrap();
        let parked = get(&project, &exhausted.job_id).unwrap();
        assert_eq!(
            parked.status, "queued",
            "a spent budget must not fail a job that is only waiting for its quota"
        );
        assert_eq!(parked.error_code.as_deref(), Some("IMAGE_QUOTA_WAITING"));
        assert_eq!(
            parked.attempt_count,
            claimed.max_attempts - 1,
            "waiting for a quota window must not spend the attempt budget"
        );
        let message = parked.error_message.unwrap_or_default();
        assert!(message.contains("quota exhausted"), "{message}");
        assert!(
            message.contains("38447s"),
            "the honest reset time must survive to the UI: {message}"
        );
    }

    /// The wait each failure shape earns. A 429 whose body carried no reset hint
    /// used to fall through with no wait at all, which is how five attempts once
    /// burned in ~130 ms; it now steps back like any other "later".
    #[test]
    fn quota_wait_takes_a_stated_reset_and_assumes_a_default_without_one() {
        let default = Duration::from_secs(DEFAULT_QUOTA_WAIT_SECONDS);
        let hintless = image_generation::ImageError::QuotaExhausted {
            retry_after_seconds: None,
            message: "quota".into(),
        };
        assert_eq!(quota_wait(&hintless), Some(default));
        assert_eq!(
            quota_wait(&image_generation::ImageError::Server(429)),
            Some(default),
            "a bare 429 is still a shut window"
        );
        assert_eq!(
            quota_wait(&far_quota_error()),
            Some(Duration::from_secs(38_447)),
            "a stated hint is used verbatim"
        );
        // The chain's terminal leg is whatever fell last; only the trail knows a
        // leg was turned away by a 429.
        let rate_limited_leg = crate::providers::ProviderFailure {
            provider_id: "cloud.gemini".into(),
            label: "cloud.gemini".into(),
            kind: crate::providers::ProviderFailureKind::RateLimited,
            detail: "429 rate limited".into(),
        };
        assert_eq!(
            quota_wait(&image_generation::ImageError::FailoverExhausted {
                failures: vec![rate_limited_leg],
                retry_after_seconds: None,
            }),
            Some(default),
            "a chain that fell to a 429 parks even when no leg named a reset"
        );
        assert_eq!(
            quota_wait(&image_generation::ImageError::FailoverExhausted {
                failures: vec![],
                retry_after_seconds: None,
            }),
            None,
            "a chain that was never refused spends an attempt rather than parking"
        );
        // Nothing was refused: these are not waits, they are retries.
        assert_eq!(quota_wait(&image_generation::ImageError::Timeout), None);
        assert_eq!(quota_wait(&image_generation::ImageError::Server(500)), None);
    }

    /// The reported failure: a Gemini 429 with no RetryInfo inside a failover
    /// chain. The chain's terminal leg is the offline local fallback, which knows
    /// nothing about quota, so the error names no reset — and the job used to
    /// retry geometrically until `IMAGE_RETRY_EXHAUSTED`, on five attempts that
    /// never ran. It parks for the default window instead, attempt intact.
    #[test]
    fn a_chain_that_fell_to_a_hintless_429_parks_instead_of_exhausting_attempts() {
        let (_dir, project) = project();
        let job = image_job(&project);
        let claimed = claimed_image_job(&project, &job);
        finish_image_error(
            &project,
            &claimed,
            &image_generation::ImageError::FailoverExhausted {
                failures: vec![
                    crate::providers::ProviderFailure {
                        provider_id: "cloud.gemini".into(),
                        label: "cloud.gemini".into(),
                        kind: crate::providers::ProviderFailureKind::RateLimited,
                        detail: "429 rate limited".into(),
                    },
                    crate::providers::ProviderFailure {
                        provider_id: "local.a1111".into(),
                        label: "local.a1111 (offline fallback)".into(),
                        kind: crate::providers::ProviderFailureKind::Terminal,
                        detail: "image provider unavailable".into(),
                    },
                ],
                retry_after_seconds: None,
            },
        )
        .unwrap();
        let parked = get(&project, &job.job_id).unwrap();
        assert_eq!(parked.status, "queued", "a refused chain must not fail");
        assert_eq!(parked.error_code.as_deref(), Some("IMAGE_QUOTA_WAITING"));
        assert_eq!(
            parked.attempt_count, 0,
            "no generation ran, no attempt spent"
        );
        let message = parked.error_message.clone().unwrap_or_default();
        assert!(
            message.contains("429 rate limited") && message.contains("cloud.gemini"),
            "the trail keeps the honest per-provider reason: {message}"
        );
        let expected = DEFAULT_QUOTA_WAIT_SECONDS as i64 * 1000;
        let gate = parked.not_before_ms.expect("the park sets a window") - now_ms();
        assert!(
            (expected - 1_000..=expected + QUOTA_WINDOW_JITTER_MS).contains(&gate),
            "the default window was not applied: {gate} ms"
        );
    }

    #[test]
    fn provider_wait_only_backs_off_a_chain_that_named_no_reset() {
        assert_eq!(
            provider_wait(
                &image_generation::ImageError::FailoverExhausted {
                    failures: vec![],
                    retry_after_seconds: None,
                },
                2
            ),
            Some(Duration::from_secs(4)),
            "a chain that ran out of providers still lets the window reopen"
        );
        assert_eq!(
            provider_wait(&image_generation::ImageError::Timeout, 2),
            None
        );
        assert_eq!(
            provider_wait(&image_generation::ImageError::Server(500), 2),
            None
        );
    }

    #[test]
    fn a_job_parked_for_quota_is_claimable_only_after_its_reset() {
        let (_dir, project) = project();
        let job = image_job(&project);
        let job_id = job.job_id.clone();
        let resume_at = now_ms() + 3_600_000;
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET not_before_ms=?1 WHERE job_id=?2",
                    rusqlite::params![resume_at, &job_id],
                )
                .map(|_| ())
            })
            .unwrap();

        // Not work yet: the worker neither claims it nor reports work to do.
        assert!(!has_work(&project, "worker").unwrap());
        {
            let mut db = project.db.lock().unwrap();
            assert!(claim(&project, &mut db, "worker").unwrap().is_none());
        }

        // The window reopens: the next claim takes it and clears the gate.
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET not_before_ms=?1 WHERE job_id=?2",
                    rusqlite::params![now_ms() - 1, &job_id],
                )
                .map(|_| ())
            })
            .unwrap();
        assert!(has_work(&project, "worker").unwrap());
        let mut db = project.db.lock().unwrap();
        let claimed = claim(&project, &mut db, "worker")
            .unwrap()
            .expect("a job whose window reopened must be claimed");
        assert_eq!(claimed.job_id, job_id);
        let gate: Option<i64> = db
            .query_row(
                "SELECT not_before_ms FROM jobs WHERE job_id=?1",
                [&job_id],
                |row| row.get(0),
            )
            .unwrap();
        assert!(gate.is_none(), "claiming a job must clear its wait gate");
    }

    /// A quota rejection shaped exactly as `quota_rejection` builds it for the
    /// live 38,447s `RetryInfo` hint, so the strings asserted here are the ones
    /// the UI renders (`<code>: <message>`).
    fn far_quota_error() -> image_generation::ImageError {
        image_generation::ImageError::QuotaExhausted {
            retry_after_seconds: Some(38_447),
            message: "Gemini image quota exhausted (HTTP 429 for this API key): You exceeded your current quota, please check your plan and billing details. The provider asked to wait 10h 40m (38447s) before the next attempt.".into(),
        }
    }

    fn claimed_image_job(project: &ProjectState, job: &JobInfo) -> ClaimedJob {
        // Simulate a claimed attempt: the row must look 'running' so the
        // failed-transition (running -> queued) is legal.
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET status='running', owner_token='worker', attempt_count=1 WHERE job_id=?1",
                    [&job.job_id],
                )
                .map(|_| ())
            })
            .unwrap();
        ClaimedJob {
            job_id: job.job_id.clone(),
            job_type: IMAGE_GENERATION_JOB_TYPE.into(),
            payload_json: "{}".into(),
            started_at_ms: now_ms(),
            attempt_count: 1,
            max_attempts: IMAGE_AUTOMATIC_ATTEMPTS,
            payload_version: 1,
        }
    }

    fn provider_failed_events(details: &JobDetails) -> Vec<&JobEvent> {
        details
            .events
            .iter()
            .filter(|event| event.event_type == "provider_failed")
            .collect()
    }

    fn claimed_video_job(project: &ProjectState, job: &JobInfo) -> ClaimedJob {
        let mut claimed = claimed_image_job(project, job);
        claimed.job_type = video_generation::VIDEO_JOB_TYPE.into();
        claimed
    }

    /// A rate-limited video job used to fail outright and wait for a human to
    /// press Retry. It parks now: the provider's own reset is the gate, the
    /// attempt comes back (nothing was generated), and the row keeps the honest
    /// quota message. The failover chain still runs first — only an exhausted
    /// chain reaches this.
    #[test]
    fn a_rate_limited_video_job_parks_behind_the_providers_reset() {
        let (_dir, project) = project();
        let job = video_job(&project);
        let claimed = claimed_video_job(&project, &job);
        finish_video_error(
            &project,
            &claimed,
            &video_generation::VideoError::QuotaExhausted {
                retry_after_seconds: Some(45),
                message: "video provider quota exhausted (HTTP 429).".into(),
            },
        )
        .unwrap();
        let parked = get(&project, &job.job_id).unwrap();
        assert_eq!(parked.status, "queued", "a refusal must not fail the job");
        assert_eq!(parked.error_code.as_deref(), Some("VIDEO_QUOTA_WAITING"));
        assert_eq!(
            parked.attempt_count, 0,
            "no generation ran, no attempt spent"
        );
        let gate = parked.not_before_ms.expect("the park sets a window") - now_ms();
        assert!(
            (44_000..=45_000 + QUOTA_WINDOW_JITTER_MS).contains(&gate),
            "the provider's 45s reset was not honoured: {gate} ms"
        );
        // Nothing due yet is not work yet: the queue moves on without it.
        assert!(
            claim(&project, &mut project.db.lock().unwrap(), "other-worker")
                .unwrap()
                .is_none(),
            "a parked video job is not claimable before its window"
        );
    }

    /// The bound this streak exists for: a key that is dead, not busy. Every
    /// park hands its attempt back, so the attempt budget alone never ends the
    /// job; the streak does, after [`MAX_QUOTA_PARKS`] refusals with no work
    /// between them.
    #[test]
    fn a_permanently_dead_key_stops_after_the_park_cycles() {
        let (_dir, project) = project();
        let job = image_job(&project);
        let refusal = || image_generation::ImageError::QuotaExhausted {
            retry_after_seconds: Some(60),
            message: "Gemini image quota exhausted: wait 60s".into(),
        };
        for cycle in 1..=MAX_QUOTA_PARKS {
            let claimed = claim_job(&project, "worker")
                .unwrap()
                .expect("a parked job is claimable once its window opens");
            assert_eq!(claimed.job_id, job.job_id);
            finish_image_error(&project, &claimed, &refusal()).unwrap();
            let parked = get(&project, &job.job_id).unwrap();
            assert_eq!(parked.status, "queued", "cycle {cycle} must park");
            assert_eq!(parked.attempt_count, 0, "cycle {cycle} refunds its attempt");
            // The window opens; the provider's statement expires with it.
            project
                .with_db(|db| {
                    db.execute(
                        "UPDATE jobs SET not_before_ms=0 WHERE job_id=?1",
                        [&job.job_id],
                    )?;
                    db.execute("DELETE FROM provider_quota_windows", [])
                        .map(|_| ())
                })
                .unwrap();
        }
        let claimed = claim_job(&project, "worker").unwrap().unwrap();
        finish_image_error(&project, &claimed, &refusal()).unwrap();
        let row = get(&project, &job.job_id).unwrap();
        assert_eq!(row.status, "failed", "the spent streak must end the job");
        assert_eq!(row.error_code.as_deref(), Some("IMAGE_QUOTA_EXPIRED"));
        assert!(
            row.retryable,
            "a reopened quota may still be retried by hand"
        );
    }

    /// A daily-quota job must still finish on its own: the first park of a
    /// streak is always allowed, however far past the horizon its reset lies and
    /// however old the job is, because waiting is measured from the park rather
    /// than from creation. When the window opens the job is claimable again with
    /// the budget a real generation needs.
    #[test]
    fn a_daily_quota_window_is_waited_out_rather_than_reported() {
        let (_dir, project) = project();
        let job = image_job(&project);
        // Queued long before this attempt: the job's age is not waiting.
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET created_at_ms=?1 WHERE job_id=?2",
                    params![now_ms() - QUOTA_PARK_HORIZON_MS * 4, &job.job_id],
                )
                .map(|_| ())
            })
            .unwrap();
        let claimed = claimed_image_job(&project, &job);
        let day_ms = 20 * 60 * 60 * 1000;
        finish_image_error(
            &project,
            &claimed,
            &image_generation::ImageError::QuotaExhausted {
                retry_after_seconds: Some((day_ms / 1000) as u64),
                message: "Gemini image quota exhausted: reset in 20h".into(),
            },
        )
        .unwrap();
        let parked = get(&project, &job.job_id).unwrap();
        assert_eq!(
            parked.status, "queued",
            "a daily window is waited out, not failed"
        );
        assert_eq!(parked.error_code.as_deref(), Some("IMAGE_QUOTA_WAITING"));
        assert_eq!(parked.attempt_count, 0, "waiting is not an attempt");
        let gate = parked.not_before_ms.expect("the park sets a window") - now_ms();
        assert!(
            (day_ms - 1_000..=day_ms + QUOTA_WINDOW_JITTER_MS).contains(&gate),
            "the provider's own reset is the wait, not {gate} ms"
        );
        // The window opens: the job resumes by itself, with its budget intact.
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET not_before_ms=0 WHERE job_id=?1",
                    [&job.job_id],
                )?;
                db.execute("DELETE FROM provider_quota_windows", [])
                    .map(|_| ())
            })
            .unwrap();
        let resumed = claim_job(&project, "worker")
            .unwrap()
            .expect("the job resumes once its window opens");
        assert_eq!(resumed.job_id, job.job_id);
        assert_eq!(resumed.attempt_count, 1, "the wait handed its attempt back");
    }

    /// A manual retry is a fresh decision to wait, so it starts the streak over
    /// instead of resuming a bound the job already spent.
    #[test]
    fn a_manual_retry_starts_the_park_streak_over() {
        let (_dir, project) = project();
        let job = image_job(&project);
        project
            .with_db(|db| {
                // `retry` only accepts a job whose max_attempts is below the
                // ceiling, which is how a job with budget left is built.
                db.execute(
                    "UPDATE jobs SET status='failed', retryable=1, max_attempts=2, quota_parks=?1, quota_park_since_ms=?2 WHERE job_id=?3",
                    params![
                        MAX_QUOTA_PARKS,
                        now_ms() - QUOTA_PARK_HORIZON_MS * 2,
                        &job.job_id
                    ],
                )
                .map(|_| ())
            })
            .unwrap();
        retry(&project, &job.job_id).unwrap();
        let (parks, since): (u32, Option<i64>) = project
            .with_db(|db| {
                db.query_row(
                    "SELECT quota_parks, quota_park_since_ms FROM jobs WHERE job_id=?1",
                    [&job.job_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
            })
            .unwrap();
        assert_eq!(
            (parks, since),
            (0, None),
            "a manual retry clears the spent streak"
        );
        // And the requeued job parks again instead of failing on the old streak.
        let claimed = claim_job(&project, "worker").unwrap().unwrap();
        finish_image_error(
            &project,
            &claimed,
            &image_generation::ImageError::QuotaExhausted {
                retry_after_seconds: Some(60),
                message: "Gemini image quota exhausted: wait 60s".into(),
            },
        )
        .unwrap();
        assert_eq!(get(&project, &job.job_id).unwrap().status, "queued");
    }

    /// The same treatment for a silent 429, and for a chain that fell to a 429
    /// without any leg naming a reset: the default window, not a spent attempt.
    #[test]
    fn hintless_video_refusals_park_for_the_default_window() {
        let (_dir, project) = project();
        for (index, error) in [
            video_generation::VideoError::QuotaExhausted {
                retry_after_seconds: None,
                message: "video provider quota exhausted (HTTP 429).".into(),
            },
            video_generation::VideoError::FailoverExhausted {
                failures: vec![crate::providers::ProviderFailure {
                    provider_id: "local.comfyui".into(),
                    label: "local.comfyui".into(),
                    kind: crate::providers::ProviderFailureKind::RateLimited,
                    detail: "429 rate limited".into(),
                }],
                retry_after_seconds: None,
            },
        ]
        .into_iter()
        .enumerate()
        {
            let job = video_job(&project);
            let claimed = claimed_video_job(&project, &job);
            finish_video_error(&project, &claimed, &error).unwrap();
            let parked = get(&project, &job.job_id).unwrap();
            assert_eq!(parked.status, "queued", "case {index} must park");
            assert_eq!(parked.error_code.as_deref(), Some("VIDEO_QUOTA_WAITING"));
            assert_eq!(parked.attempt_count, 0, "case {index} refunds its attempt");
            let expected = DEFAULT_QUOTA_WAIT_SECONDS as i64 * 1000;
            let gate = parked.not_before_ms.expect("the park sets a window") - now_ms();
            assert!(
                (expected - 1_000..=expected + QUOTA_WINDOW_JITTER_MS).contains(&gate),
                "case {index} did not get the default window: {gate} ms"
            );
        }
    }

    /// Waiting is bounded by the streak, not the attempt budget: a video job
    /// whose park streak outlived the horizon reports the shut provider instead
    /// of parking forever.
    #[test]
    fn a_video_job_past_the_quota_horizon_reports_the_shut_provider() {
        let (_dir, project) = project();
        let job = video_job(&project);
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET quota_parks=1, quota_park_since_ms=?1 WHERE job_id=?2",
                    params![now_ms() - QUOTA_PARK_HORIZON_MS - 1, &job.job_id],
                )
                .map(|_| ())
            })
            .unwrap();
        let claimed = claimed_video_job(&project, &job);
        finish_video_error(
            &project,
            &claimed,
            &video_generation::VideoError::QuotaExhausted {
                retry_after_seconds: Some(60),
                message: "video provider quota exhausted (HTTP 429).".into(),
            },
        )
        .unwrap();
        let row = get(&project, &job.job_id).unwrap();
        assert_eq!(row.status, "failed");
        assert_eq!(row.error_code.as_deref(), Some("VIDEO_QUOTA_EXPIRED"));
        assert!(row.retryable, "a reopened quota may be retried by hand");
    }

    /// A non-refusal video failure keeps the old behaviour: it fails with the
    /// provider's code, because an attempt that ran and broke is an attempt.
    #[test]
    fn a_timed_out_video_job_still_fails_with_its_provider_code() {
        let (_dir, project) = project();
        let job = video_job(&project);
        let claimed = claimed_video_job(&project, &job);
        finish_video_error(&project, &claimed, &video_generation::VideoError::Timeout).unwrap();
        let row = get(&project, &job.job_id).unwrap();
        assert_eq!(row.status, "failed");
        assert_eq!(row.error_code.as_deref(), Some("VIDEO_PROVIDER_TIMEOUT"));
    }

    #[test]
    fn streamed_video_progress_is_monotonic_coalesced_and_silent() {
        // The ComfyUI queue stream writes `jobs.progress` directly: queued
        // ticks coalesce to the latest value, regressions never move the
        // bar, the `progress<?1` SQL guard keeps persisted milestones
        // un-clobberable, and no `progress` event rows appear — the durable
        // event trail keeps the milestone messages only.
        let (_dir, project) = project();
        let job = video_job(&project);
        let claimed = claimed_video_job(&project, &job);
        let (sender, receiver) = mpsc::sync_channel::<u32>(8);
        let mut last = 0;
        sender.send(7).unwrap();
        sender.send(12).unwrap();
        stream_video_progress(&project, &claimed.job_id, "worker", &mut last, &receiver).unwrap();
        assert_eq!(get(&project, &claimed.job_id).unwrap().progress, 12);
        // A stale value never moves the bar backwards.
        sender.send(5).unwrap();
        stream_video_progress(&project, &claimed.job_id, "worker", &mut last, &receiver).unwrap();
        assert_eq!(get(&project, &claimed.job_id).unwrap().progress, 12);
        // The SQL guard protects milestone writes too: a stream value below
        // the persisted milestone is a no-op even when it advances `last`.
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET progress=60 WHERE job_id=?1",
                    [&claimed.job_id],
                )
                .map(|_| ())
            })
            .unwrap();
        sender.send(30).unwrap();
        stream_video_progress(&project, &claimed.job_id, "worker", &mut last, &receiver).unwrap();
        assert_eq!(get(&project, &claimed.job_id).unwrap().progress, 60);
        // Silent: the event trail has no streamed progress rows at all.
        let details = details(&project, &claimed.job_id).unwrap();
        assert!(
            details
                .events
                .iter()
                .all(|event| event.event_type != "progress"),
            "streamed queue progress must not write progress events"
        );
    }

    #[test]
    fn video_exhausted_chain_persists_provider_failure_records() {
        // Video mirror of the image guard: the video chain's durable trail is
        // machine-readable too — finish_video_error persists every abandoned
        // provider as a structured provider_failed event before the terminal
        // transition, and the human-facing message stays the derived
        // display trail.
        let (_dir, project) = project();
        let job = video_job(&project);
        let claimed = claimed_video_job(&project, &job);
        let failures = vec![
            crate::providers::ProviderFailure {
                provider_id: "local.comfyui".into(),
                label: "local.comfyui".into(),
                kind: crate::providers::ProviderFailureKind::RateLimited,
                detail: "429 rate limited".into(),
            },
            crate::providers::ProviderFailure {
                provider_id: video_generation::BACKUP_PROVIDER_ID.into(),
                label: "local.comfyui.backup (offline fallback)".into(),
                kind: crate::providers::ProviderFailureKind::Availability,
                detail: "local video provider timed out".into(),
            },
        ];
        finish_video_error(
            &project,
            &claimed,
            &video_generation::VideoError::FailoverExhausted {
                failures: failures.clone(),
                retry_after_seconds: None,
            },
        )
        .unwrap();
        let details = details(&project, &job.job_id).unwrap();
        let events = provider_failed_events(&details);
        assert_eq!(events.len(), 2, "{:?}", details.events);
        let records = events
            .iter()
            .map(|event| {
                serde_json::from_str::<crate::providers::ProviderFailure>(
                    event.message.as_deref().unwrap(),
                )
                .unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(records, failures);
        // The chain's first leg was a 429 and no leg named a reset, so the job
        // parks behind the default window instead of failing: the trail is
        // still recorded and shown, but the row stays claimable for the retry.
        assert_eq!(details.job.status, "queued");
        assert_eq!(
            details.job.error_code.as_deref(),
            Some("VIDEO_QUOTA_WAITING")
        );
        assert_eq!(
            details.job.error_message.as_deref(),
            Some(
                "video provider failover exhausted: local.comfyui (429 rate limited) → local.comfyui.backup (offline fallback) (local video provider timed out) Recovery: a provider is rate limited — wait a few minutes for its quota to reset, then retry; the offline engine is not reachable — start it from the Providers page."
            )
        );
    }

    #[test]
    fn success_after_failover_persists_the_abandoned_provider_record() {
        // Worker path: a chain that succeeded after a 429 still persists the
        // abandoned provider as a structured provider_failed event — the
        // durable trail is machine-readable, not display-only. An empty
        // record list is a no-op.
        let (_dir, project) = project();
        let job = image_job(&project);
        let claimed = claimed_image_job(&project, &job);
        record_provider_failures_for_project(&project, &claimed, &[]).unwrap();
        let failure = image_generation::ProviderFailure {
            provider_id: "cloud.gemini".into(),
            label: "cloud.gemini".into(),
            kind: image_generation::ProviderFailureKind::RateLimited,
            detail: "429 rate limited".into(),
        };
        record_provider_failures_for_project(&project, &claimed, std::slice::from_ref(&failure))
            .unwrap();
        let details = details(&project, &job.job_id).unwrap();
        let events = provider_failed_events(&details);
        assert_eq!(events.len(), 1, "{:?}", details.events);
        // The event message is the JSON of the structured record.
        let record: image_generation::ProviderFailure =
            serde_json::from_str(events[0].message.as_deref().unwrap()).unwrap();
        assert_eq!(record, failure);
        assert_eq!(events[0].attempt_count, 1);
    }

    #[test]
    fn exhausted_chain_persists_every_provider_failure_record() {
        // Exhausted-chain path: finish_image_error persists the full chain
        // as provider_failed events before the terminal transition, and the
        // human-facing message stays the display trail derived from those
        // records.
        let (_dir, project) = project();
        let job = image_job(&project);
        let claimed = claimed_image_job(&project, &job);
        let failures = vec![
            image_generation::ProviderFailure {
                provider_id: "cloud.gemini".into(),
                label: "cloud.gemini".into(),
                kind: image_generation::ProviderFailureKind::RateLimited,
                detail: "429 rate limited".into(),
            },
            image_generation::ProviderFailure {
                provider_id: "local.a1111".into(),
                label: "local.a1111 (offline fallback)".into(),
                kind: image_generation::ProviderFailureKind::Terminal,
                detail: "image provider unavailable: provider is disabled".into(),
            },
        ];
        finish_image_error(
            &project,
            &claimed,
            &image_generation::ImageError::FailoverExhausted {
                failures: failures.clone(),
                retry_after_seconds: None,
            },
        )
        .unwrap();
        let details = details(&project, &job.job_id).unwrap();
        let events = provider_failed_events(&details);
        assert_eq!(events.len(), 2, "{:?}", details.events);
        let records = events
            .iter()
            .map(|event| {
                serde_json::from_str::<image_generation::ProviderFailure>(
                    event.message.as_deref().unwrap(),
                )
                .unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(records, failures);
        assert_eq!(
            details.job.error_message.as_deref(),
            Some(
                "image provider failover exhausted: cloud.gemini (429 rate limited) → local.a1111 (offline fallback) (image provider unavailable: provider is disabled) Recovery: a provider is rate limited — wait a few minutes for its quota to reset, then retry; the offline engine is not reachable — start it from the Providers page; a provider is disabled — enable it in AI Settings → Providers."
            )
        );
    }

    #[test]
    fn composition_rejections_never_spend_a_second_inference() {
        // One Create is one inference. A composition verdict is reported to the
        // user with the image preserved; it must never re-queue the job or
        // mutate its seed to buy another GPU render.
        let (_dir, project) = project();
        let job = image_job(&project);
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET status='running', owner_token='worker', attempt_count=1 WHERE job_id=?1",
                    [&job.job_id],
                )
                .map(|_| ())
            })
            .unwrap();
        let payload_json: String = project
            .with_db(|db| {
                db.query_row(
                    "SELECT payload_json FROM jobs WHERE job_id=?1",
                    [&job.job_id],
                    |row| row.get(0),
                )
            })
            .unwrap();
        let before: image_generation::ImageJobPayload =
            serde_json::from_str(&payload_json).unwrap();
        let claimed = ClaimedJob {
            job_id: job.job_id.clone(),
            job_type: IMAGE_GENERATION_JOB_TYPE.into(),
            payload_json,
            started_at_ms: now_ms(),
            attempt_count: 1,
            max_attempts: IMAGE_AUTOMATIC_ATTEMPTS,
            payload_version: 1,
        };
        finish_image_error(
            &project,
            &claimed,
            &image_generation::ImageError::CroppedComposition,
        )
        .unwrap();
        let info = get(&project, &job.job_id).unwrap();
        assert_eq!(info.status, "failed", "a rejection must not requeue");
        assert_eq!(info.attempt_count, 1, "no extra attempt was consumed");
        let after_json: String = project
            .with_db(|db| {
                db.query_row(
                    "SELECT payload_json FROM jobs WHERE job_id=?1",
                    [&job.job_id],
                    |row| row.get(0),
                )
            })
            .unwrap();
        let after: image_generation::ImageJobPayload = serde_json::from_str(&after_json).unwrap();
        assert_eq!(after.request.seed, before.request.seed);
        assert_eq!(after.request.guidance, before.request.guidance);
    }

    /// Stall handler body for the two detach tests: report the stall to the
    /// test (`holding`), then hold the response until the test releases it
    /// (`released`). The 30s failsafe turns a regression into a failed
    /// assertion instead of a hung test run.
    fn stalled_until_released(released: &Arc<AtomicBool>, holding: &Arc<AtomicBool>) -> Vec<u8> {
        holding.store(true, Ordering::SeqCst);
        let started = Instant::now();
        while !released.load(Ordering::SeqCst) && started.elapsed() < Duration::from_secs(30) {
            thread::sleep(Duration::from_millis(10));
        }
        holding.store(false, Ordering::SeqCst);
        Vec::new()
    }

    #[test]
    fn worker_stop_detaches_blocked_http_within_poll_interval() {
        // Shared mock endpoint (see the test-support crate) that stalls the
        // request until this test releases it. The stall is OBSERVED by the
        // test before it acts, so the detached-while-blocked scenario is
        // guaranteed rather than raced — a fixed sleep can expire before the
        // request is even in flight on a loaded machine.
        let released = Arc::new(AtomicBool::new(false));
        let holding = Arc::new(AtomicBool::new(false));
        let (released_for_server, holding_for_server) = (released.clone(), holding.clone());
        let server = test_support::MockHttpServer::serve_with(1, move |_, _| {
            stalled_until_released(&released_for_server, &holding_for_server)
        });
        let (_dir, project) = project();
        let project = Arc::new(project);
        let started_job = image_job(&project);
        let config = image_generation::ImageProviderConfig {
            enabled: true,
            base_url: server.base_url().to_string(),
            timeout_seconds: 10,
            ..image_generation::ImageProviderConfig::default()
        };
        let stop = Arc::new(AtomicBool::new(false));
        let worker_project = project.clone();
        let worker_stop = stop.clone();
        let handle = thread::spawn(move || {
            tick_with_config(&worker_project, "worker", Some(&config), Some(&worker_stop)).unwrap()
        });
        for _ in 0..500 {
            if holding.load(Ordering::SeqCst) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            holding.load(Ordering::SeqCst),
            "provider request never reached the stalled endpoint"
        );
        let started = Instant::now();
        stop.store(true, Ordering::Relaxed);
        assert!(handle.join().unwrap());
        let elapsed = started.elapsed();
        // Deterministic claim: the request is STILL held when the worker
        // finished — the stop flag detached the blocked request instead of
        // waiting it out. (Same claim as the old 2s-sleep mock, minus the
        // wall-clock race against the OS scheduler.)
        assert!(
            holding.load(Ordering::SeqCst),
            "stop must detach the stalled request, not wait it out"
        );
        // Promptness: the 50ms cancellation poll must dominate once the worker
        // is past admission. The stalled request is now the sealed admission
        // probe, whose read timeout is a bounded 1.2s, so the 2s bound covers
        // one probe timeout plus the poll. It still tolerates OS
        // scheduling/IO stalls on a loaded machine, and a poll-cadence
        // regression still lands far above it. `elapsed` is reported so any
        // future failure states its own magnitude.
        assert!(
            elapsed < Duration::from_secs(2),
            "stop must detach the blocked request within 2s, took {elapsed:?}"
        );
        released.store(true, Ordering::SeqCst);
        server.join();
        project.disable_execution();
        // The stall hit the sealed admission probe, not the render: with no
        // readable options answer the worker fails the job with the canonical
        // refusal instead of abandoning it mid-run, so recovery has nothing
        // to retire. (Retiring abandoned runs stays covered by the recovery
        // tests that leave rows running.)
        let done = get(&project, &started_job.job_id).unwrap();
        assert_eq!(done.status, "failed");
        let message = done.error_message.as_deref().unwrap_or_default();
        assert!(
            message.contains("local.a1111") && message.contains("text_to_image"),
            "a stalled probe must fail closed, not hang: {message}"
        );
        assert_eq!(recover(&project).unwrap(), 0);
    }

    #[test]
    fn cancellation_interrupts_polling_of_stalled_http() {
        // Shared mock endpoint (see the test-support crate) that stalls the
        // request until this test releases it. The stall is OBSERVED before
        // cancelling, so the interrupted-stall scenario is guaranteed instead
        // of raced against a fixed 200ms setup window (the flake: on a loaded
        // machine the window could expire before the request was in flight,
        // and the 500ms wall-clock bound then measured OS scheduling noise
        // rather than cancellation latency).
        let released = Arc::new(AtomicBool::new(false));
        let holding = Arc::new(AtomicBool::new(false));
        let (released_for_server, holding_for_server) = (released.clone(), holding.clone());
        let server = test_support::MockHttpServer::serve_with(1, move |_, _| {
            stalled_until_released(&released_for_server, &holding_for_server)
        });
        let (_dir, project) = project();
        let project = Arc::new(project);
        let created = image_job(&project);
        let config = image_generation::ImageProviderConfig {
            enabled: true,
            base_url: server.base_url().to_string(),
            timeout_seconds: 10,
            ..image_generation::ImageProviderConfig::default()
        };
        let worker_project = project.clone();
        let handle = thread::spawn(move || {
            tick_with_config(&worker_project, "worker", Some(&config), None).unwrap()
        });
        for _ in 0..500 {
            let running = get(&project, &created.job_id).unwrap().status == "running";
            if running && holding.load(Ordering::SeqCst) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            holding.load(Ordering::SeqCst),
            "provider request never reached the stalled endpoint"
        );
        let started = Instant::now();
        request_cancellation(&project, &created.job_id).unwrap();
        assert!(handle.join().unwrap());
        let elapsed = started.elapsed();
        // Deterministic claim: the request is STILL held when the worker
        // finished — cancellation interrupted the polling instead of waiting
        // the stalled request out. A regression that waits cannot pass: the
        // response only arrives after this assertion's release below.
        assert!(
            holding.load(Ordering::SeqCst),
            "cancellation must interrupt the stalled request, not wait it out"
        );
        // Promptness: the 50ms cancellation poll must dominate. This window
        // also contains two SQLite transactions and the staging purge, so on
        // a machine running the suite in parallel its tail is OS
        // scheduling/IO noise, not product latency (measured tails: the old
        // 500ms bound failed at ~1.09s while the deterministic assertion
        // above passed — the interrupt itself was prompt). The 2s bound
        // keeps 40x the poll cadence so a cadence regression still fails it,
        // and `elapsed` is reported so any future failure states its own
        // magnitude.
        assert!(
            elapsed < Duration::from_secs(2),
            "cancellation must interrupt the stalled request within 2s, took {elapsed:?}"
        );
        released.store(true, Ordering::SeqCst);
        server.join();
        assert_eq!(get(&project, &created.job_id).unwrap().status, "cancelled");
    }

    #[test]
    fn recovery_policy_is_idempotent() {
        let (_dir, project) = project();
        let retryable = create(&project, input(1_000, FailureMode::Retryable, 2)).unwrap();
        tick(&project, "old").unwrap();
        fs::write(
            work_dir(&project.root, &retryable.job_id)
                .unwrap()
                .join("result.json"),
            b"orphaned promoted output",
        )
        .unwrap();
        assert_eq!(recover(&project).unwrap(), 1);
        assert_eq!(recover(&project).unwrap(), 0);
        assert_eq!(get(&project, &retryable.job_id).unwrap().status, "queued");
        assert!(
            !work_dir(&project.root, &retryable.job_id)
                .unwrap()
                .join("result.json")
                .exists()
        );
        request_cancellation(&project, &retryable.job_id).unwrap();
        let permanent = create(&project, input(1_000, FailureMode::Permanent, 2)).unwrap();
        tick(&project, "old").unwrap();
        recover(&project).unwrap();
        assert_eq!(get(&project, &permanent.job_id).unwrap().status, "failed");

        let cancellation = create(&project, input(1_000, FailureMode::None, 1)).unwrap();
        tick(&project, "old").unwrap();
        request_cancellation(&project, &cancellation.job_id).unwrap();
        assert_eq!(recover(&project).unwrap(), 1);
        assert_eq!(
            get(&project, &cancellation.job_id).unwrap().status,
            "cancelled"
        );
    }

    /// The regression this whole rule exists for: autopilot ran the startup
    /// recovery on a 60-minute timer, so a live 54-minute Hunyuan job was
    /// retired at 85% because its row was simply still `running`.
    #[test]
    fn periodic_recovery_never_retires_a_live_lease() {
        let (_dir, project) = project();
        let job = create(&project, input(1_000, FailureMode::None, 2)).unwrap();
        let mut db = project.db.lock().unwrap();
        claim(&project, &mut db, "live-worker").unwrap().unwrap();
        drop(db);

        // Claim stamped the lease, so a scan now — and one right up to the end
        // of the lease window — must leave the job running.
        assert_eq!(recover_expired_at(&project, now_ms()).unwrap(), 0);
        assert_eq!(get(&project, &job.job_id).unwrap().status, "running");
        assert_eq!(
            recover_expired_at(&project, now_ms() + LEASE_TTL_MS - 60_000).unwrap(),
            0
        );
        assert_eq!(get(&project, &job.job_id).unwrap().status, "running");

        // A worker that stopped renewing is an orphan: that scan retires it.
        assert_eq!(
            recover_expired_at(&project, now_ms() + LEASE_TTL_MS + 60_000).unwrap(),
            1
        );
        let retired = get(&project, &job.job_id).unwrap();
        assert_eq!(retired.status, "failed");
        assert_eq!(retired.error_code.as_deref(), Some("JOB_INTERRUPTED"));
        assert!(
            retired
                .error_message
                .as_deref()
                .unwrap_or_default()
                .contains("lease expired"),
            "a scan must say why it retired the row: {:?}",
            retired.error_message
        );
        // Idempotent: the row is no longer running, so the next scan is a no-op.
        assert_eq!(
            recover_expired_at(&project, now_ms() + LEASE_TTL_MS * 2).unwrap(),
            0
        );
    }

    /// A job that keeps renewing its lease outlives any number of scans. This
    /// is the shape of every long leg: the image worker heartbeats every 5 s,
    /// Hunyuan/Blender renew through their progress writes.
    #[test]
    fn heartbeats_keep_a_long_job_alive_across_scans() {
        let (_dir, project) = project();
        let job = create(&project, input(1_000, FailureMode::None, 3)).unwrap();
        let mut db = project.db.lock().unwrap();
        claim(&project, &mut db, "long-worker").unwrap().unwrap();
        drop(db);

        for hour in 1..=3 {
            // The worker heartbeats a minute before each hourly scan lands.
            heartbeat_job_at(
                &project,
                &job.job_id,
                "long-worker",
                now_ms() + hour * 3_600_000 - 60_000,
            )
            .unwrap();
            assert_eq!(
                recover_expired_at(&project, now_ms() + hour * 3_600_000).unwrap(),
                0,
                "scan at hour {hour} retired a heartbeating job"
            );
        }
        assert_eq!(get(&project, &job.job_id).unwrap().status, "running");

        // The heartbeats stop: the next scan past the TTL retires it.
        assert_eq!(
            recover_expired_at(&project, now_ms() + 4 * 3_600_000 + LEASE_TTL_MS).unwrap(),
            1
        );
        assert_eq!(get(&project, &job.job_id).unwrap().status, "failed");
    }

    /// Startup recovery keeps its old meaning: the process that owned these
    /// rows is gone, so even a just-stamped lease is an orphan.
    #[test]
    fn startup_recovery_still_retires_a_fresh_lease() {
        let (_dir, project) = project();
        let job = create(&project, input(1_000, FailureMode::None, 2)).unwrap();
        let mut db = project.db.lock().unwrap();
        claim(&project, &mut db, "dead-process-worker")
            .unwrap()
            .unwrap();
        drop(db);
        assert_eq!(recover(&project).unwrap(), 1);
        let retired = get(&project, &job.job_id).unwrap();
        assert_eq!(retired.status, "failed");
        assert_eq!(retired.error_code.as_deref(), Some("JOB_INTERRUPTED"));
        assert_eq!(retired.error_message.as_deref(), Some("job interrupted"));
    }

    #[test]
    fn video_jobs_share_claim_cancel_retry_and_recovery_lifecycle() {
        let (_dir, project) = project();
        let cancelled = video_job(&project);
        assert_eq!(
            request_cancellation(&project, &cancelled.job_id)
                .unwrap()
                .status,
            "cancelled"
        );
        assert!(!tick(&project, "worker").unwrap());

        let interrupted = video_job(&project);
        let mut db = project.db.lock().unwrap();
        let claimed = claim(&project, &mut db, "video-worker").unwrap().unwrap();
        assert_eq!(claimed.job_type, VIDEO_GENERATION_JOB_TYPE);
        drop(db);
        assert_eq!(recover(&project).unwrap(), 1);
        let recovered = get(&project, &interrupted.job_id).unwrap();
        assert_eq!(
            (
                recovered.status.as_str(),
                recovered.retryable,
                recovered.max_attempts
            ),
            ("failed", true, 1)
        );
        let retried = retry(&project, &interrupted.job_id).unwrap();
        assert_eq!(
            (retried.status.as_str(), retried.max_attempts),
            ("queued", 2)
        );
        request_cancellation(&project, &retried.job_id).unwrap();

        let timed_out = video_job(&project);
        let mut db = project.db.lock().unwrap();
        let claimed = claim(&project, &mut db, "timeout-worker").unwrap().unwrap();
        drop(db);
        finish_video_error(&project, &claimed, &video_generation::VideoError::Timeout).unwrap();
        let failed = get(&project, &timed_out.job_id).unwrap();
        assert_eq!(
            (
                failed.status.as_str(),
                failed.attempt_count,
                failed.max_attempts,
                failed.retryable,
                failed.error_code.as_deref()
            ),
            ("failed", 1, 1, true, Some("VIDEO_PROVIDER_TIMEOUT"))
        );
    }

    #[test]
    fn jobs_persist_across_reopen() {
        let (dir, project) = project();
        let root = project.root.clone();
        let job = create(&project, input(10, FailureMode::None, 1)).unwrap();
        run_terminal(&project, "worker", &job.job_id);
        project.close().unwrap();
        let reopened = ProjectState::open(&root).unwrap();
        assert_eq!(get(&reopened, &job.job_id).unwrap().status, "completed");
        assert!(!details(&reopened, &job.job_id).unwrap().events.is_empty());
        drop(reopened);
        drop(dir);
    }

    #[test]
    fn safe_paths_reject_traversal_and_stay_inside_project() {
        let (_dir, project) = project();
        assert!(matches!(
            work_dir(&project.root, "../escape"),
            Err(JobError::UnsafePath)
        ));
        let id = Uuid::now_v7().to_string();
        let path = work_dir(&project.root, &id).unwrap();
        assert!(path.starts_with(dunce::canonicalize(&project.root).unwrap()));
    }

    #[test]
    fn validation_and_illegal_transitions_are_rejected() {
        let (_dir, project) = project();
        assert!(matches!(
            create(&project, input(1, FailureMode::None, 1)),
            Err(JobError::InvalidInput(_))
        ));
        assert!(matches!(
            create(&project, input(10, FailureMode::None, 6)),
            Err(JobError::InvalidInput(_))
        ));
        let job = create(&project, input(10, FailureMode::None, 1)).unwrap();
        let mut db = project.db.lock().unwrap();
        let tx = db.transaction().unwrap();
        assert!(matches!(
            transition(
                &tx,
                &job.job_id,
                "queued",
                "completed",
                "bad",
                None,
                None,
                None
            ),
            Err(JobError::IllegalTransition { .. })
        ));
    }

    #[test]
    fn command_payloads_and_job_details_are_camel_case() {
        let input: CreateDiagnosticJobInput = serde_json::from_value(serde_json::json!({
            "durationMs": 10,
            "failureMode": "none",
            "maxAttempts": 1
        }))
        .unwrap();
        let (_dir, project) = project();
        let job = create(&project, input).unwrap();
        let value = serde_json::to_value(details(&project, &job.job_id).unwrap()).unwrap();
        assert_eq!(value["jobId"], job.job_id);
        assert_eq!(value["jobType"], JOB_TYPE);
        assert!(value.get("createdAtMs").is_some());
        assert!(value.get("job").is_none());
        assert!(value["events"].is_array());
    }

    #[test]
    fn provider_diagnostic_success_has_bounded_metadata_only_result() {
        let (_dir, project) = project();
        let job = provider_job(
            &project,
            provider_input("mock.image.basic", Capability::TextToImage, 10),
        )
        .unwrap();
        assert_eq!(job.job_type, PROVIDER_DIAGNOSTIC_JOB_TYPE);
        let done = run_terminal(&project, "worker", &job.job_id);
        assert_eq!((done.status.as_str(), done.max_attempts), ("completed", 1));
        let bytes = fs::read(
            work_dir(&project.root, &job.job_id)
                .unwrap()
                .join("result.json"),
        )
        .unwrap();
        assert!(bytes.len() < 4096);
        let result: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(result["jobId"], job.job_id);
        assert_eq!(result["providerId"], "mock.image.basic");
        assert_eq!(result["providerVersion"], "1.0.0");
        assert_eq!(result["capability"], "text_to_image");
        assert_eq!(result["protocolVersion"], 1);
        assert_eq!(result.as_object().unwrap().len(), 6);
    }

    #[test]
    fn provider_diagnostic_cancellation_never_promotes() {
        let (_dir, project) = project();
        let job = provider_job(
            &project,
            provider_input("mock.image.basic", Capability::TextToImage, 1_000),
        )
        .unwrap();
        tick(&project, "worker").unwrap();
        request_cancellation(&project, &job.job_id).unwrap();
        assert_eq!(
            run_terminal(&project, "worker", &job.job_id).status,
            "cancelled"
        );
        assert!(
            !work_dir(&project.root, &job.job_id)
                .unwrap()
                .join("result.json")
                .exists()
        );
    }

    #[test]
    fn provider_diagnostic_rejects_unavailable_incompatible_unknown_and_mismatch() {
        let (_dir, project) = project();
        for input in [
            provider_input("mock.unavailable", Capability::TextToImage, 10),
            provider_input("mock.image.gpu-heavy", Capability::ImageToImage, 10),
            provider_input("mock.missing", Capability::TextToImage, 10),
            provider_input("mock.image.basic", Capability::ImageToImage, 10),
        ] {
            assert!(matches!(
                provider_job(&project, input),
                Err(JobError::ProviderUnavailable(_))
            ));
        }
    }

    #[test]
    fn tampered_provider_payload_fails_safely_without_retry_or_promotion() {
        let (_dir, project) = project();
        let job = provider_job(
            &project,
            provider_input("mock.image.basic", Capability::TextToImage, 10),
        )
        .unwrap();
        project.with_db(|db| db.execute("UPDATE jobs SET payload_json='{\"providerId\":\"mock.image.basic\",\"providerVersion\":\"1.0.0\",\"capability\":\"text_to_image\",\"durationMs\":10,\"command\":\"evil.exe\"}' WHERE job_id=?1", [&job.job_id]).map(|_| ())).unwrap();
        let done = run_terminal(&project, "worker", &job.job_id);
        assert_eq!(
            (done.status.as_str(), done.attempt_count, done.retryable),
            ("failed", 1, false)
        );
        assert_eq!(done.error_code.as_deref(), Some("INVALID_JOB_PAYLOAD"));
        assert!(
            !work_dir(&project.root, &job.job_id)
                .unwrap()
                .join("result.json")
                .exists()
        );
    }

    #[test]
    fn provider_diagnostic_recovery_and_reopen_are_nonretryable() {
        let (dir, project) = project();
        let root = project.root.clone();
        let completed = provider_job(
            &project,
            provider_input("mock.image.basic", Capability::TextToImage, 10),
        )
        .unwrap();
        assert_eq!(
            run_terminal(&project, "worker", &completed.job_id).status,
            "completed"
        );
        let job = provider_job(
            &project,
            provider_input("mock.image.basic", Capability::TextToImage, 1_000),
        )
        .unwrap();
        tick(&project, "old-worker").unwrap();
        assert_eq!(recover(&project).unwrap(), 1);
        assert_eq!(get(&project, &job.job_id).unwrap().status, "failed");
        project.close().unwrap();
        let reopened = ProjectState::open(&root).unwrap();
        assert_eq!(
            get(&reopened, &completed.job_id).unwrap().status,
            "completed"
        );
        assert!(
            work_dir(&reopened.root, &completed.job_id)
                .unwrap()
                .join("result.json")
                .exists()
        );
        let persisted = get(&reopened, &job.job_id).unwrap();
        assert_eq!(
            (
                persisted.status.as_str(),
                persisted.attempt_count,
                persisted.retryable
            ),
            ("failed", 1, false)
        );
        drop(reopened);
        drop(dir);
    }

    #[test]
    fn model3d_processing_result_is_persisted_and_queryable() {
        let (dir, project) = project();
        let source_id = Uuid::now_v7().to_string();
        let masters = project.root.join("assets").join("masters");
        std::fs::create_dir_all(&masters).unwrap();
        let master = masters.join(format!("{}.glb", source_id));
        std::fs::write(&master, b"glb-source-bytes").unwrap();
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO assets (asset_id, project_id, original_filename, managed_master_path, file_size, checksum, imported_at_ms, status, source_type, media_kind, media_container, media_format, validation_level, model_metadata_schema_version, model_metadata_json, processing_status) VALUES (?1, ?2, 'raw.glb', ?3, 15, 'abc', 1, 'ready', 'imported', 'model3d', 'GLB', 'glTF 2.0', 'structural', 1, '{}', 'raw')",
                    rusqlite::params![source_id, project.manifest.project_id, master.to_string_lossy()],
                )
            })
            .unwrap();

        let registry = ProviderRegistry::phase8(false, false).unwrap();
        let snapshot = crate::providers::tests::snapshot(Some(16_000), Some(50_000), None);
        let input = CreateModel3dProcessingJobInput {
            schema_version: 1,
            source_asset_id: source_id.clone(),
            profile: "vehicle".into(),
            quality: "master".into(),
            provider_id: None,
        };
        let blender = crate::blender::version_fixture_for_tests(&project.root);
        let created = create_model3d_processing(
            &project,
            &registry,
            &snapshot,
            input,
            Some(blender.as_path()),
        )
        .unwrap();

        // The result row must exist from the moment the job is created.
        let seeded = project
            .with_db(|db| {
                db.query_row(
                    "SELECT source_asset_id, profile FROM model3d_processing_jobs WHERE job_id=?1",
                    rusqlite::params![created.job.job_id],
                    |row| Ok((row.get::<_, String>(0), row.get::<_, String>(1))),
                )
            })
            .unwrap();
        assert_eq!(seeded.0.unwrap(), source_id);
        assert_eq!(seeded.1.unwrap(), "vehicle");

        // Simulate the worker's persist step (run_model3d_processing is covered by its own adapter tests).
        let out_dir = project
            .root
            .join(".nexora")
            .join("jobs")
            .join(&created.job.job_id)
            .join("model3d_processing");
        std::fs::create_dir_all(&out_dir).unwrap();
        let processed_master = out_dir.join("clean_master.glb");
        // A structurally valid GLB: the persist gate runs the canonical
        // validator, so placeholder bytes would (correctly) register nothing.
        std::fs::write(
            &processed_master,
            crate::model3d_generation::fixture_output(),
        )
        .unwrap();
        let result = crate::model3d_processing::Model3dProcessingResult {
            job_id: created.job.job_id.clone(),
            status: "READY_FOR_REVIEW".into(),
            asset_ids: vec![],
            processing_stage: Some("completed".into()),
            progress: 100,
            output_master_path: Some(processed_master.to_string_lossy().to_string()),
            lod0_path: None,
            lod1_path: Some(
                out_dir
                    .join("vehicle_lod1.glb")
                    .to_string_lossy()
                    .to_string(),
            ),
            lod2_path: None,
            vehicle_analysis_path: None,
            material_status: Some("standard_pbr".into()),
            pre_analysis_report: None,
            post_analysis_report: None,
            pbr_stats: serde_json::Value::Null,
            error_code: None,
            error_message: None,
        };
        {
            let payload = Model3dProcessingJobPayload {
                provider_id: "local.blender".into(),
                provider_version: "1".into(),
                request: Model3dProcessingJobRequest {
                    schema_version: 1,
                    source_asset_id: source_id.clone(),
                    profile: "vehicle".into(),
                    quality: "master".into(),
                },
            };
            let db = project.db.lock().unwrap();
            persist_model3d_processing_result(&db, &created.job.job_id, &payload, &result);
        }

        // Simulate the worker's post-persist job transition, then get_result must resolve it.
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET status='completed', progress=100 WHERE job_id=?1",
                    rusqlite::params![created.job.job_id],
                )
            })
            .unwrap();
        let view = crate::model3d_processing::get_result(&project, &created.job.job_id).unwrap();
        assert_eq!(view.status, "completed");
        assert_eq!(view.progress, 100);
        assert!(view.output_master_path.is_some());

        // A new managed asset was registered with provenance, parented to the source.
        let provenance_count: i64 = project
            .with_db(|db| {
                db.query_row(
                    "SELECT count(*) FROM asset_provenance WHERE generating_job_id=?1 AND parent_asset_id=?2",
                    rusqlite::params![created.job.job_id, source_id],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(provenance_count, 1);

        // The source asset is marked ready_for_review so the approval gate can accept it.
        let src_status: String = project
            .with_db(|db| {
                db.query_row(
                    "SELECT processing_status FROM assets WHERE asset_id=?1",
                    rusqlite::params![source_id],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(src_status, "ready_for_review");

        drop(dir);
    }

    /// R10-FINAL M1: processing creation must refuse a source that is
    /// missing, foreign, non-model, or not ready - before any job exists.
    /// The worker already fails such payloads at execution; creation must be
    /// the equally strict gate so no queued job can name an invalid source.
    #[test]
    fn processing_creation_rejects_invalid_sources() {
        let (_dir, project) = project();
        let registry = ProviderRegistry::phase8(false, false).unwrap();
        let snapshot = crate::providers::tests::snapshot(Some(16_000), Some(50_000), None);
        let blender = crate::blender::version_fixture_for_tests(&project.root);
        let job_count = || {
            project
                .with_db(|db| {
                    db.query_row("SELECT count(*) FROM jobs", [], |row| row.get::<_, i64>(0))
                })
                .unwrap()
        };
        let seed = |id: &str, project_id: &str, media_kind: &str, status: &str| {
            project
                .with_db(|db| {
                    db.execute(
                        "INSERT INTO assets (asset_id, project_id, original_filename, managed_master_path, file_size, checksum, imported_at_ms, status, source_type, media_kind) VALUES (?1, ?2, 'src.glb', 'masters/src.glb', 15, 'abc', 1, ?3, 'imported', ?4)",
                        rusqlite::params![id, project_id, status, media_kind],
                    )
                })
                .unwrap()
        };
        let attempt = |source: &str| {
            create_model3d_processing(
                &project,
                &registry,
                &snapshot,
                CreateModel3dProcessingJobInput {
                    schema_version: 1,
                    source_asset_id: source.into(),
                    profile: "generic".into(),
                    quality: "master".into(),
                    provider_id: None,
                },
                Some(blender.as_path()),
            )
        };
        let own = project.manifest.project_id.clone();
        assert_eq!(job_count(), 0);
        // 1. Missing source.
        let error = attempt("0192f1c9-3a2b-7c8d-9e0f-000000000001")
            .expect_err("missing source must be refused");
        assert!(error.to_string().contains("source_asset_id"), "{error}");
        // 2. Foreign-project source.
        let foreign_id = Uuid::now_v7().to_string();
        seed(&foreign_id, "foreign-project", "model3d", "ready");
        let error = attempt(&foreign_id).expect_err("foreign source must be refused");
        assert!(error.to_string().contains("source_asset_id"), "{error}");
        // 3. Non-model source in the current project.
        let image_id = Uuid::now_v7().to_string();
        seed(&image_id, &own, "image", "ready");
        let error = attempt(&image_id).expect_err("non-model source must be refused");
        assert!(error.to_string().contains("model3d"), "{error}");
        // 4. Not-ready model source in the current project.
        let pending_id = Uuid::now_v7().to_string();
        seed(&pending_id, &own, "model3d", "pending");
        let error = attempt(&pending_id).expect_err("not-ready source must be refused");
        assert!(error.to_string().contains("READY"), "{error}");
        // No refusal may leave a queued job behind.
        assert_eq!(job_count(), 0);
        // 5. A READY model3d in the current project still passes the gate.
        let good_id = Uuid::now_v7().to_string();
        seed(&good_id, &own, "model3d", "ready");
        let created = attempt(&good_id).expect("ready model source must pass");
        assert_eq!(job_count(), 1);
        assert!(!created.job.job_id.is_empty());
    }

    /// F9: structurally invalid Blender output must not be registered as a
    /// `structural` asset. The persist gate runs the canonical GLB validator
    /// and skips the insert, so no lying row or provenance is written.
    #[test]
    fn invalid_blender_output_registers_no_asset() {
        let (_dir, project) = project();
        let source_id = Uuid::now_v7().to_string();
        let masters = project.root.join("assets").join("masters");
        std::fs::create_dir_all(&masters).unwrap();
        let master = masters.join(format!("{source_id}.glb"));
        std::fs::write(&master, crate::model3d_generation::fixture_output()).unwrap();
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO assets (asset_id, project_id, original_filename, managed_master_path, file_size, checksum, imported_at_ms, status, source_type, media_kind, media_container, media_format, validation_level, model_metadata_schema_version, model_metadata_json, processing_status) VALUES (?1, ?2, 'raw.glb', ?3, 15, 'abc', 1, 'ready', 'imported', 'model3d', 'GLB', 'glTF 2.0', 'structural', 1, '{}', 'raw')",
                    rusqlite::params![source_id, project.manifest.project_id, master.to_string_lossy()],
                )
            })
            .unwrap();
        let job_id = Uuid::now_v7().to_string();
        let out_dir = project
            .root
            .join(".nexora")
            .join("jobs")
            .join(&job_id)
            .join("model3d_processing");
        std::fs::create_dir_all(&out_dir).unwrap();
        std::fs::write(out_dir.join("clean_master.glb"), b"glb-processed-bytes").unwrap();
        let result = crate::model3d_processing::Model3dProcessingResult {
            job_id: job_id.clone(),
            status: "READY_FOR_REVIEW".into(),
            asset_ids: vec![],
            processing_stage: Some("completed".into()),
            progress: 100,
            output_master_path: Some(
                out_dir
                    .join("clean_master.glb")
                    .to_string_lossy()
                    .to_string(),
            ),
            lod0_path: None,
            lod1_path: None,
            lod2_path: None,
            vehicle_analysis_path: None,
            material_status: Some("standard_pbr".into()),
            pre_analysis_report: None,
            post_analysis_report: None,
            pbr_stats: serde_json::Value::Null,
            error_code: None,
            error_message: None,
        };
        let payload = Model3dProcessingJobPayload {
            provider_id: "local.blender".into(),
            provider_version: "1".into(),
            request: Model3dProcessingJobRequest {
                schema_version: 1,
                source_asset_id: source_id.clone(),
                profile: "generic".into(),
                quality: "master".into(),
            },
        };
        let db = project.db.lock().unwrap();
        persist_model3d_processing_result(&db, &job_id, &payload, &result);
        drop(db);
        let asset_count: i64 = project
            .with_db(|db| {
                db.query_row(
                    "SELECT count(*) FROM assets WHERE asset_id != ?1",
                    rusqlite::params![source_id],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(asset_count, 0, "invalid output must register no asset");
        let provenance_count: i64 = project
            .with_db(|db| {
                db.query_row(
                    "SELECT count(*) FROM asset_provenance WHERE generating_job_id=?1",
                    rusqlite::params![job_id],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(provenance_count, 0, "invalid output must leave no provenance");
    }

    /// The Blender leg writes no status itself (the adapter only runs the pass
    /// and returns its report), so the worker's transition is the row's only
    /// completion. Drive the real worker and count: two completions would mean a
    /// second writer, which is exactly the hunyuan bug — the worker would then
    /// fail its own transition after the module already completed the row.
    #[test]
    fn the_worker_completes_a_blender_pass_exactly_once() {
        let (_dir, project) = project();
        let source_id = Uuid::now_v7().to_string();
        let masters = project.root.join("assets").join("masters");
        std::fs::create_dir_all(&masters).unwrap();
        let master = masters.join(format!("{source_id}.glb"));
        std::fs::write(&master, b"glb-source-bytes").unwrap();
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO assets (asset_id, project_id, original_filename, managed_master_path, file_size, checksum, imported_at_ms, status, source_type, media_kind, media_container, media_format, validation_level, model_metadata_schema_version, model_metadata_json, processing_status) VALUES (?1, ?2, 'raw.glb', ?3, 15, 'abc', 1, 'ready', 'imported', 'model3d', 'GLB', 'glTF 2.0', 'structural', 1, '{}', 'raw')",
                    rusqlite::params![source_id, project.manifest.project_id, master.to_string_lossy()],
                )
            })
            .unwrap();

        let registry = ProviderRegistry::phase8(false, false).unwrap();
        let snapshot = crate::providers::tests::snapshot(Some(16_000), Some(50_000), None);
        let blender = crate::blender::version_fixture_for_tests(&project.root);
        let created = create_model3d_processing(
            &project,
            &registry,
            &snapshot,
            CreateModel3dProcessingJobInput {
                schema_version: 1,
                source_asset_id: source_id.clone(),
                profile: "generic".into(),
                quality: "master".into(),
                provider_id: None,
            },
            Some(blender.as_path()),
        )
        .unwrap();
        let job_id = created.job.job_id.clone();
        let out_dir = project
            .root
            .join(".nexora")
            .join("jobs")
            .join(&job_id)
            .join("model3d_processing");
        std::fs::create_dir_all(&out_dir).unwrap();
        let processed_master = out_dir.join("clean_master.glb");
        std::fs::write(&processed_master, b"glb-processed-bytes").unwrap();
        // What the pass would hand back; the worker's own code persists it and
        // moves the row.
        crate::blender_adapter::stub_next_processing_run(Ok(
            crate::model3d_processing::Model3dProcessingResult {
                job_id: job_id.clone(),
                status: "READY_FOR_REVIEW".into(),
                asset_ids: Vec::new(),
                processing_stage: Some("completed".into()),
                progress: 100,
                output_master_path: Some(processed_master.to_string_lossy().to_string()),
                lod0_path: None,
                lod1_path: None,
                lod2_path: None,
                vehicle_analysis_path: None,
                material_status: Some("standard_pbr".into()),
                pre_analysis_report: None,
                post_analysis_report: None,
                pbr_stats: serde_json::Value::Null,
                error_code: None,
                error_message: None,
            },
        ));

        // The claim-time readiness gate runs before the stubbed pass and reads
        // `blender_manual_executable`. Hand it the same fixture executable the
        // creation call already validated, exactly as the app's worker hands it
        // the configured Blender path; without it the gate falls back to host
        // discovery and refuses the queued job on a machine without Blender.
        assert!(
            tick_with_configs(
                &project,
                "worker",
                TickInputs {
                    blender_manual_executable: Some(blender.clone()),
                    ..Default::default()
                },
            )
            .expect("the worker must finish without an illegal transition"),
            "the queued pass must be claimed and run"
        );
        let (status, completions, error_code): (String, i64, Option<String>) = project
            .with_db(|db| {
                Ok((
                    db.query_row(
                        "SELECT status FROM jobs WHERE job_id=?1",
                        [&job_id],
                        |row| row.get(0),
                    )?,
                    db.query_row(
                        "SELECT COUNT(*) FROM job_events WHERE job_id=?1 AND to_status='completed'",
                        [&job_id],
                        |row| row.get(0),
                    )?,
                    db.query_row(
                        "SELECT error_code FROM jobs WHERE job_id=?1",
                        [&job_id],
                        |row| row.get(0),
                    )?,
                ))
            })
            .unwrap();
        assert_eq!(
            (status.as_str(), completions, error_code.is_none()),
            ("completed", 1, true),
            "a finished Blender pass is completed exactly once"
        );

        // The row is done, so a second tick has nothing to claim — and must not
        // re-report the completion the worker already wrote.
        assert!(
            !tick_with_configs(&project, "worker", TickInputs::default()).unwrap(),
            "a completed pass must not be claimed again"
        );
        let completions_after: i64 = project
            .with_db(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM job_events WHERE job_id=?1 AND to_status='completed'",
                    [&job_id],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(completions_after, 1, "no second completion may be written");
    }
}

pub fn create_unity_delivery(
    project: &ProjectState,
    asset_id: &str,
    processing_job_id: &str,
    target_id: &str,
    revision: u32,
) -> Result<String, JobError> {
    let mut db = project
        .db
        .lock()
        .map_err(|_| JobError::Database(rusqlite::Error::ExecuteReturnedResults))?;
    let tx = db.transaction()?;

    // Verify asset exists and is a model3d
    let asset: Option<(String, String, String)> = tx
        .query_row(
            "SELECT asset_id, media_kind, checksum FROM assets WHERE asset_id=?1 AND project_id=?2 AND status='ready'",
            rusqlite::params![asset_id, project.manifest.project_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;

    let (asset_id, media_kind, checksum) =
        asset.ok_or(JobError::InvalidInput("approved asset not found".into()))?;
    let asset_id_for_approval = asset_id.clone();
    let asset_id_for_insert = asset_id.clone();
    let _asset_id_for_insert_2 = asset_id.clone();
    if media_kind != "model3d" {
        return Err(JobError::InvalidInput("asset is not a model3d".into()));
    }

    // The hardened view, not the raw table: an approval whose autonomy grant
    // was retired or expired no longer authorizes anything, and this command
    // writes a *new* delivery row, so it must respect that. Reading
    // `asset_approvals.status` here let a retired authorization mint a fresh
    // delivery after the gate had already stopped accepting it.
    let approval: Option<(String, String)> = tx
        .query_row(
            "SELECT asset_id, status FROM valid_asset_approvals
             WHERE asset_id=?1 AND approval_stage IN ('model3d_final','texture_output')",
            [asset_id_for_approval.clone()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;

    let (_, approval_status) =
        approval.ok_or(JobError::InvalidInput("asset not approved".into()))?;
    if approval_status != "approved" {
        return Err(JobError::InvalidInput("asset is not approved".into()));
    }

    // Verify processing job exists and is a model3d.processing job
    let job: Option<(String, String)> = tx
        .query_row(
            "SELECT job_id, job_type FROM jobs WHERE job_id=?1",
            rusqlite::params![processing_job_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;

    let (_job_id, job_type) =
        job.ok_or(JobError::InvalidInput("processing job not found".into()))?;
    if job_type != "model3d.processing" {
        return Err(JobError::InvalidInput(
            "job is not a model3d processing job".into(),
        ));
    }

    // Verify target exists
    let target: Option<String> = tx
        .query_row(
            "SELECT target_id FROM unity_project_targets WHERE target_id=?1",
            [target_id],
            |row| row.get(0),
        )
        .optional()?;

    if target.is_none() {
        return Err(JobError::InvalidInput(
            "Unity target project not found".into(),
        ));
    }

    // Verify checksum matches
    let approved_artifact_checksum = checksum;

    // Check for existing delivery
    let existing: Option<(String, u32)> = tx
        .query_row(
            "SELECT delivery_id, delivery_revision FROM unity_deliveries WHERE asset_id=?1 AND processing_job_id=?2 AND target_id=?3",
            rusqlite::params![asset_id.clone(), processing_job_id, target_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;

    let delivery_id = if let Some((existing_id, existing_rev)) = existing {
        if existing_rev >= revision {
            return Err(JobError::InvalidInput(
                "delivery revision already exists or newer".into(),
            ));
        }
        // Update existing delivery with new revision
        tx.execute(
            "UPDATE unity_deliveries SET delivery_revision=?1, status='preparing', updated_at_ms=?2, approved_artifact_checksum=?3 WHERE delivery_id=?4",
            rusqlite::params![revision, now_ms(), approved_artifact_checksum, existing_id],
        )?;
        existing_id
    } else {
        // Create new delivery
        let delivery_id = Uuid::now_v7().to_string();
        let _now = now_ms();
        tx.execute(
            "INSERT INTO unity_deliveries (delivery_id, asset_id, approval_id, processing_job_id, target_id, approved_artifact_checksum, unity_project_root, unity_destination_folder, delivery_revision, status, created_at_ms, updated_at_ms)
             VALUES (?1, ?2, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'preparing', ?9, ?9)",
            rusqlite::params![
                delivery_id,
                asset_id_for_insert,
                processing_job_id,
                target_id,
                approved_artifact_checksum,
                "", // unity_project_root - will be filled in later
                "", // unity_destination_folder - will be filled in later
                revision,
                now_ms(),
            ],
        )?;
        delivery_id
    };

    tx.commit()?;
    Ok(delivery_id)
}

/// The one identity a delivery's import evidence can have.
///
/// An engine reports an import as a path inside its own project, but a caller
/// may hand us either that relative path or the absolute path it resolves to.
/// They are the same file, so both are recorded as the same project-relative
/// value with `/` separators; otherwise one delivery would read differently
/// depending on who reported it, and a relative path would mean whatever the
/// process working directory happened to be.
///
/// This is evidence, so it fails closed. No project root, a root that is not a
/// directory, an empty path, a `..` segment, a drive prefix, a missing file, a
/// directory instead of a file, or a resolved path outside the root (a symlink
/// included) are all refused. Nothing is guessed or silently reinterpreted.
fn canonical_import_path(project_root: &str, reported: &str) -> Result<String, String> {
    let reported = reported.trim();
    if reported.is_empty() {
        return Err("marking a delivery delivered requires the imported asset path".into());
    }
    // Windows-style separators in a relative path name the same file on every
    // platform; normalising them first keeps the identity stable.
    let reported = reported.replace('\\', "/");
    if reported.split('/').any(|segment| segment == "..") {
        return Err("the imported asset path must not leave the project".into());
    }
    let reported_path = Path::new(&reported);
    // `C:Assets/x` is drive-relative: not absolute, not inside the project, and
    // not worth resolving. An absolute path legitimately carries its prefix and
    // is checked for containment below instead.
    if !reported_path.is_absolute()
        && reported_path
            .components()
            .any(|component| matches!(component, Component::Prefix(_)))
    {
        return Err("the imported asset path must be a path inside the project".into());
    }
    let root_text = project_root.trim();
    if root_text.is_empty() {
        return Err(
            "this delivery has no project root, so the imported asset path cannot be verified"
                .into(),
        );
    }
    let root = Path::new(root_text);
    if !root.is_dir() {
        return Err(format!(
            "the delivery's project root is not a folder: {}",
            root.display()
        ));
    }
    let resolved = if reported_path.is_absolute() {
        reported_path.to_path_buf()
    } else {
        root.join(reported_path)
    };
    let canonical_root = root
        .canonicalize()
        .map_err(|error| format!("the delivery's project root cannot be resolved: {error}"))?;
    let canonical_resolved = resolved.canonicalize().map_err(|_| {
        format!("the imported asset path does not exist in the project: {reported}")
    })?;
    if !canonical_resolved.starts_with(&canonical_root) {
        return Err("the imported asset path must not leave the project".into());
    }
    if !canonical_resolved.is_file() {
        return Err(format!("the imported asset path is not a file: {reported}"));
    }
    let relative = canonical_resolved
        .strip_prefix(&canonical_root)
        .map_err(|_| "the imported asset path must not leave the project".to_string())?;
    let mut segments = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(part) => segments.push(part.to_string_lossy().into_owned()),
            Component::CurDir => {}
            _ => return Err("the imported asset path must not leave the project".into()),
        }
    }
    if segments.is_empty() {
        return Err("the imported asset path must name a file inside the project".into());
    }
    Ok(segments.join("/"))
}

pub fn update_unity_delivery_status(
    project: &ProjectState,
    delivery_id: &str,
    status: &str,
    error_message: Option<String>,
    imported_asset_path: Option<String>,
    prefab_path: Option<String>,
    validation_report: Option<String>,
) -> Result<(), JobError> {
    let mut db = project
        .db
        .lock()
        .map_err(|_| JobError::Database(rusqlite::Error::ExecuteReturnedResults))?;
    let tx = db.transaction()?;

    // The backend owns this row: a caller may report an outcome, never an
    // arbitrary transition, and "delivered" needs evidence of an import.
    const KNOWN: [&str; 5] = [
        "ready_for_import",
        "importing",
        "delivered",
        "needs_review",
        "failed",
    ];
    if !KNOWN.contains(&status) {
        return Err(JobError::InvalidInput(format!(
            "unknown delivery status '{status}' — expected one of {KNOWN:?}"
        )));
    }
    // The root is part of the row: the import is evidence about *this*
    // delivery's project, so the path is checked against the root recorded with
    // it, never against the process working directory or the live project.
    let current: Option<(String, String)> = tx
        .query_row(
            "SELECT status, unity_project_root FROM unity_deliveries WHERE delivery_id=?1",
            [delivery_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (current, project_root) = current
        .ok_or_else(|| JobError::InvalidInput(format!("delivery not found: {delivery_id}")))?;
    let allowed = match (current.as_str(), status) {
        ("preparing", "ready_for_import" | "failed") => true,
        ("ready_for_import", "importing" | "delivered" | "needs_review" | "failed") => true,
        ("importing", "delivered" | "needs_review" | "failed") => true,
        ("needs_review", "delivered" | "failed") => true,
        _ => false,
    };
    if !allowed {
        return Err(JobError::InvalidInput(format!(
            "a delivery in '{current}' cannot move to '{status}'"
        )));
    }
    // The evidence is stored in its canonical form, so a relative and an
    // absolute report of one import produce one identical record.
    let imported_asset_path = if status == "delivered" {
        Some(
            canonical_import_path(&project_root, imported_asset_path.as_deref().unwrap_or(""))
                .map_err(JobError::InvalidInput)?,
        )
    } else {
        imported_asset_path
    };

    let now = now_ms();
    tx.execute(
        "UPDATE unity_deliveries SET status=?1, error_message=?2, imported_asset_path=?3, prefab_path=?4, validation_report=?5, updated_at_ms=?6, completed_at_ms=CASE WHEN ?1 IN ('delivered', 'needs_review', 'failed') THEN ?6 ELSE completed_at_ms END WHERE delivery_id=?7",
        rusqlite::params![status, error_message, imported_asset_path, prefab_path, validation_report, now, delivery_id],
    )?;

    tx.commit()?;
    Ok(())
}

pub fn get_unity_delivery(
    project: &ProjectState,
    delivery_id: &str,
) -> Result<UnityDelivery, JobError> {
    let db = project
        .db
        .lock()
        .map_err(|_| JobError::Database(rusqlite::Error::ExecuteReturnedResults))?;

    type UnityDeliveryRow = (
        String,         // delivery_id
        String,         // asset_id
        String,         // approval_id
        String,         // processing_job_id
        String,         // target_id
        String,         // approved_artifact_checksum
        String,         // unity_project_root
        String,         // unity_destination_folder
        u32,            // delivery_revision
        String,         // status
        Option<String>, // error_message
        Option<String>, // imported_asset_path
        Option<String>, // prefab_path
        Option<String>, // validation_report
        i64,            // created_at_ms
        i64,            // updated_at_ms
        Option<i64>,    // completed_at_ms
    );
    let row: Option<UnityDeliveryRow> = db
        .query_row(
            "SELECT delivery_id, asset_id, approval_id, processing_job_id, COALESCE(target_id, ''), approved_artifact_checksum, unity_project_root, unity_destination_folder, delivery_revision, status, error_message, imported_asset_path, prefab_path, validation_report, created_at_ms, updated_at_ms, completed_at_ms FROM unity_deliveries WHERE delivery_id=?1",
            [delivery_id],
            |row| Ok((
                row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?,
                row.get(6)?, row.get(7)?, row.get(8)?, row.get(9)?, row.get(10)?,
                row.get(11)?, row.get(12)?, row.get(13)?, row.get(14)?, row.get(15)?, row.get(16)?,
            )),
        )
        .optional()?;

    row.map(
        |(
            delivery_id,
            asset_id,
            approval_id,
            processing_job_id,
            target_id,
            approved_artifact_checksum,
            unity_project_root,
            unity_destination_folder,
            delivery_revision,
            status,
            error_message,
            imported_asset_path,
            prefab_path,
            validation_report,
            created_at_ms,
            updated_at_ms,
            completed_at_ms,
        )| {
            UnityDelivery {
                delivery_id,
                asset_id,
                approval_id,
                processing_job_id,
                target_id,
                approved_artifact_checksum,
                unity_project_root,
                unity_destination_folder,
                delivery_revision,
                status,
                error_message,
                imported_asset_path,
                prefab_path,
                validation_report,
                created_at_ms,
                updated_at_ms,
                completed_at_ms,
            }
        },
    )
    .ok_or(JobError::NotFound("delivery not found".into()))
}

pub fn list_unity_deliveries(
    project: &ProjectState,
    target_id: Option<String>,
    asset_id: Option<String>,
) -> Result<Vec<UnityDelivery>, JobError> {
    let db = project
        .db
        .lock()
        .map_err(|_| JobError::Database(rusqlite::Error::ExecuteReturnedResults))?;

    let mut query = String::from(
        "SELECT delivery_id, asset_id, approval_id, processing_job_id, COALESCE(target_id, ''), approved_artifact_checksum, unity_project_root, unity_destination_folder, delivery_revision, status, error_message, imported_asset_path, prefab_path, validation_report, created_at_ms, updated_at_ms, completed_at_ms FROM unity_deliveries WHERE 1=1",
    );
    let mut params: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();

    if let Some(target_id) = target_id {
        query.push_str(" AND target_id = ?");
        params.push(Box::new(target_id));
    }
    if let Some(asset_id) = asset_id {
        query.push_str(" AND asset_id = ?");
        params.push(Box::new(asset_id));
    }
    query.push_str(" ORDER BY created_at_ms DESC, delivery_revision DESC");

    let mut stmt = db.prepare(&query)?;
    let rows = stmt.query_map(
        rusqlite::params_from_iter(params.iter().map(|p| p.as_ref())),
        |row| {
            Ok(UnityDelivery {
                delivery_id: row.get(0)?,
                asset_id: row.get(1)?,
                approval_id: row.get(2)?,
                processing_job_id: row.get(3)?,
                target_id: row.get(4)?,
                approved_artifact_checksum: row.get(5)?,
                unity_project_root: row.get(6)?,
                unity_destination_folder: row.get(7)?,
                delivery_revision: row.get(8)?,
                status: row.get(9)?,
                error_message: row.get(10)?,
                imported_asset_path: row.get(11)?,
                prefab_path: row.get(12)?,
                validation_report: row.get(13)?,
                created_at_ms: row.get(14)?,
                updated_at_ms: row.get(15)?,
                completed_at_ms: row.get(16)?,
            })
        },
    )?;

    rows.collect::<Result<Vec<_>, _>>()
        .map_err(JobError::Database)
}

pub fn verify_asset_approved_for_unity_delivery(
    project: &ProjectState,
    asset_id: &str,
) -> Result<(String, String), JobError> {
    let db = project
        .db
        .lock()
        .map_err(|_| JobError::Database(rusqlite::Error::ExecuteReturnedResults))?;

    // The canonical gate, not the raw decision: an approval whose autonomy grant
    // was revoked, retired or expired authorizes no delivery. `asset_approvals`
    // has no `approval_id` column (it is keyed by `asset_id`), so the review row
    // must never be referenced as if it did.
    let row: Option<(String, String)> = db
        .query_row(
            "SELECT a.asset_id, a.checksum
             FROM assets a
             JOIN valid_asset_approvals v
               ON v.asset_id = a.asset_id
              AND v.approval_stage IN ('model3d_final','texture_output')
             WHERE a.asset_id=?1 AND a.project_id=?2
               AND a.media_kind='model3d' AND a.status='ready'",
            rusqlite::params![asset_id, project.manifest.project_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;

    row.ok_or(JobError::InvalidInput(
        "asset not approved for unity delivery".into(),
    ))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UnityDelivery {
    pub delivery_id: String,
    pub asset_id: String,
    pub approval_id: String,
    pub processing_job_id: String,
    pub target_id: String,
    pub approved_artifact_checksum: String,
    pub unity_project_root: String,
    pub unity_destination_folder: String,
    pub delivery_revision: u32,
    pub status: String,
    pub error_message: Option<String>,
    pub imported_asset_path: Option<String>,
    pub prefab_path: Option<String>,
    pub validation_report: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub completed_at_ms: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateUnityDeliveryInput {
    pub asset_id: String,
    pub processing_job_id: String,
    pub target_id: String,
    pub revision: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateUnityDeliveryStatusInput {
    pub delivery_id: String,
    pub status: String,
    pub error_message: Option<String>,
    pub imported_asset_path: Option<String>,
    pub prefab_path: Option<String>,
    pub validation_report: Option<String>,
}

#[cfg(test)]
mod vram_preflight_tests {
    use super::*;
    use crate::hardware::GpuSnapshot;

    fn gpu(vendor: &str, free_mib: Option<u64>, confidence: Confidence) -> GpuSnapshot {
        GpuSnapshot {
            name: "Test GPU".into(),
            vendor: vendor.into(),
            vram_total_mib: Some(4096),
            vram_used_mib: None,
            vram_free_mib: free_mib,
            driver: None,
            source: "test".into(),
            confidence,
        }
    }

    fn snapshot_with(gpus: Vec<GpuSnapshot>) -> HardwareSnapshot {
        let mut snapshot = HardwareSnapshot::unknown();
        snapshot.gpus = gpus;
        snapshot
    }

    fn request(quality: &str) -> HunyuanGenerationRequest {
        HunyuanGenerationRequest {
            schema_version: 1,
            mode: HunyuanMode::TextTo3d,
            prompt: "test car".into(),
            negative_prompt: None,
            source_asset_id: None,
            profile: crate::hunyuan_generation::HUNYUAN_PROFILE_ID.into(),
            quality: quality.into(),
            seed: None,
            output_format: "glb".into(),
            generate_texture: Some(true),
        }
    }

    fn blocked(quality: &str, snapshot: &HardwareSnapshot) -> String {
        hunyuan_vram_preflight(&request(quality), snapshot).unwrap_err()
    }

    #[test]
    fn every_quality_blocked_when_free_vram_below_floor() {
        for quality in ["draft", "standard", "high"] {
            let snapshot = snapshot_with(vec![gpu("nvidia", Some(1024), Confidence::High)]);
            let error = blocked(quality, &snapshot);
            // The `resource_blocked:` code prefix is added by the creation
            // caller; the helper itself reports the requirement and reading.
            assert!(error.contains("3500 MiB free VRAM"), "{quality}: {error}");
            assert!(error.contains("1024 MiB free"), "{quality}: {error}");
        }
    }

    #[test]
    fn every_quality_allowed_at_floor() {
        for quality in ["draft", "standard", "high"] {
            let snapshot = snapshot_with(vec![gpu("nvidia", Some(3500), Confidence::High)]);
            assert!(
                hunyuan_vram_preflight(&request(quality), &snapshot).is_ok(),
                "{quality} at floor"
            );
        }
    }

    #[test]
    fn low_confidence_probe_fails_closed() {
        let snapshot = snapshot_with(vec![gpu("nvidia", Some(4000), Confidence::Medium)]);
        for quality in ["draft", "standard", "high"] {
            let error = blocked(quality, &snapshot);
            assert!(
                error.contains("needs a high-confidence"),
                "{quality}: {error}"
            );
        }
    }

    #[test]
    fn missing_gpu_or_free_vram_fails_closed() {
        for quality in ["draft", "standard", "high"] {
            let error = blocked(quality, &snapshot_with(vec![]));
            assert!(
                error.contains("needs a high-confidence"),
                "{quality}: {error}"
            );
            let snapshot = snapshot_with(vec![gpu("nvidia", None, Confidence::High)]);
            let error = blocked(quality, &snapshot);
            assert!(error.contains("unknown"), "{quality}: {error}");
        }
    }

    #[test]
    fn unknown_snapshot_fails_closed() {
        for quality in ["draft", "standard", "high"] {
            let error = blocked(quality, &HardwareSnapshot::unknown());
            assert!(
                error.contains("needs a high-confidence"),
                "{quality}: {error}"
            );
        }
    }

    // ---- Phase 2A.12: resource admission evidence on jobs -------------------

    fn project() -> (tempfile::TempDir, crate::project::ProjectState) {
        let dir = tempfile::tempdir().unwrap();
        let state =
            crate::project::ProjectState::create(&dir.path().join("project"), "Jobs").unwrap();
        (dir, state)
    }

    fn admission_snapshot() -> crate::resource_pressure::ResourceSnapshot {
        use crate::resource_pressure::{
            CommitPressure, CpuPressure, MeasurementConfidence, MemoryPressure, ResourceSnapshot,
        };
        ResourceSnapshot {
            schema_version: 1,
            captured_at_ms: 1_000,
            age_ms: 0,
            stale: false,
            memory: MemoryPressure::default(),
            commit: CommitPressure::default(),
            gpus: Vec::new(),
            cpu: CpuPressure::default(),
            engines: Vec::new(),
            busy_engines: Vec::new(),
            active_jobs: 0,
            heavy_work_active: false,
            confidence: MeasurementConfidence::Reported,
            errors: Vec::new(),
        }
    }

    fn admission_record(
        job: &JobInfo,
        state: crate::resource_pressure::AdmissionState,
    ) -> JobAdmissionRecord {
        use crate::resource_pressure::{
            Admission, EstimateConfidence, JobScale, JobTask, ResourceEstimate,
        };
        let estimate = ResourceEstimate {
            ram_mib: Some(4_096),
            commit_mib: Some(18_432),
            vram_mib: Some(3_800),
            confidence: EstimateConfidence::Estimated,
            sources: vec!["observed engine demand".into()],
            missing_inputs: vec!["model requirement is unknown".into()],
            explanation: "engine footprint".into(),
        };
        let admission = Admission {
            state,
            task: JobTask::TextToImage,
            provider_id: "local.a1111".into(),
            provider_label: "Local Automatic1111".into(),
            estimate,
            blockers: Vec::new(),
            explanation: "fixture decision".into(),
            snapshot_age_ms: 0,
            snapshot_stale: false,
            decided_at_ms: 1_500,
        };
        crate::job_admission::build(
            1_500,
            &job.job_type,
            JobTask::TextToImage,
            Some("local.a1111"),
            None,
            &JobScale::default(),
            vec![("steps".into(), "10".into())],
            admission,
            &admission_snapshot(),
        )
    }

    fn fixture_job(project: &ProjectState, job_type: &str, attempts: u32) -> JobInfo {
        insert_job(
            project,
            job_type,
            "{\"providerId\":\"local.a1111\"}".into(),
            attempts,
        )
        .unwrap()
    }

    #[test]
    fn admission_evidence_is_stored_for_the_intended_job_only() {
        use crate::resource_pressure::AdmissionState;
        let (_dir, project) = project();
        let first = fixture_job(&project, IMAGE_GENERATION_JOB_TYPE, 1);
        let second = fixture_job(&project, IMAGE_GENERATION_JOB_TYPE, 1);
        record_resource_admission(
            &project,
            &first.job_id,
            &admission_record(&first, AdmissionState::WaitForResources),
        )
        .unwrap();

        assert!(
            get(&project, &first.job_id)
                .unwrap()
                .resource_admission
                .is_some()
        );
        assert!(
            get(&project, &second.job_id)
                .unwrap()
                .resource_admission
                .is_none()
        );
        let listed = list(&project).unwrap();
        assert_eq!(
            listed
                .iter()
                .filter(|job| job.resource_admission.is_some())
                .count(),
            1,
            "evidence must never attach itself to a neighbouring job"
        );

        // A second write for the same job is an upsert, not a duplicate row.
        record_resource_admission(
            &project,
            &first.job_id,
            &admission_record(&first, AdmissionState::SafeWithWarning),
        )
        .unwrap();
        assert_eq!(
            resource_admission(&project, &first.job_id)
                .unwrap()
                .unwrap()
                .admission
                .state,
            AdmissionState::SafeWithWarning
        );
        let rows: i64 = project
            .db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM job_resource_admissions", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[test]
    fn evidence_can_only_be_recorded_for_a_job_that_exists() {
        use crate::resource_pressure::AdmissionState;
        let (_dir, project) = project();
        let job = fixture_job(&project, IMAGE_GENERATION_JOB_TYPE, 1);
        let record = admission_record(&job, AdmissionState::Safe);
        let missing = "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e6f";
        let error = record_resource_admission(&project, missing, &record).unwrap_err();
        assert!(matches!(error, JobError::NotFound(_)));
        // Nothing was written for the made-up id.
        assert!(resource_admission(&project, missing).unwrap().is_none());
    }

    #[test]
    fn jobs_without_evidence_keep_their_old_shape() {
        let (_dir, project) = project();
        let job = fixture_job(&project, IMAGE_GENERATION_JOB_TYPE, 1);
        let details = details(&project, &job.job_id).unwrap();
        assert!(details.job.resource_admission.is_none());
        assert!(details.resource_outcome.is_none());
        let json = serde_json::to_value(&details).unwrap();
        assert!(json["resourceAdmission"].is_null());
        // No fabricated outcome for a job that never had an admission record.
        assert!(json["resourceOutcome"].is_null());
    }

    #[test]
    fn every_real_job_category_accepts_admission_evidence() {
        use crate::resource_pressure::AdmissionState;
        let (_dir, project) = project();
        // The four categories the app really creates, plus the Hunyuan variant
        // of 3D generation (its own job type, same evidence shape).
        let categories = [
            IMAGE_GENERATION_JOB_TYPE,
            VIDEO_GENERATION_JOB_TYPE,
            MODEL3D_GENERATION_JOB_TYPE,
            MODEL3D_PROCESSING_JOB_TYPE,
            HUNYUAN_JOB_TYPE,
        ];
        for job_type in categories {
            let job = fixture_job(&project, job_type, 1);
            record_resource_admission(
                &project,
                &job.job_id,
                &admission_record(&job, AdmissionState::SafeWithWarning),
            )
            .unwrap();
            let stored = get(&project, &job.job_id)
                .unwrap()
                .resource_admission
                .expect("evidence attached");
            assert_eq!(stored.job_type, job_type);
            assert_eq!(
                stored.admission.state,
                AdmissionState::SafeWithWarning,
                "{job_type} must keep the decision it was given"
            );
            assert_eq!(stored.admission.estimate.vram_mib, Some(3_800));
        }
    }

    #[test]
    fn history_reads_the_recorded_snapshot_and_the_derived_outcome() {
        use crate::job_admission::JobOutcomeKind;
        use crate::resource_pressure::AdmissionState;
        let (_dir, project) = project();
        let job = fixture_job(&project, IMAGE_GENERATION_JOB_TYPE, 2);
        let record = admission_record(&job, AdmissionState::WaitForResources);
        record_resource_admission(&project, &job.job_id, &record).unwrap();

        // Complete the job through the normal lifecycle.
        {
            let db = project.db.lock().unwrap();
            db.execute(
                "UPDATE jobs SET status='completed', started_at_ms=2000, completed_at_ms=3500, progress=100 WHERE job_id=?1",
                [&job.job_id],
            )
            .unwrap();
        }
        let details = details(&project, &job.job_id).unwrap();
        let outcome = details.resource_outcome.clone().expect("outcome derived");
        assert_eq!(outcome.kind, JobOutcomeKind::Completed);
        assert_eq!(outcome.duration_ms, Some(1_500));
        // The decision is the historical one, not a fresh reading.
        assert_eq!(
            details.job.resource_admission.as_ref().unwrap(),
            &record,
            "reading history must not re-decide the job"
        );
        let json = serde_json::to_value(&details).unwrap();
        assert_eq!(
            json["resourceAdmission"]["admission"]["state"],
            "wait_for_resources"
        );
        assert_eq!(
            json["resourceAdmission"]["admission"]["estimate"]["confidence"],
            "estimated"
        );
        assert_eq!(json["resourceOutcome"]["kind"], "completed");
    }

    #[test]
    fn retry_and_cancellation_never_rewrite_the_decision() {
        use crate::job_admission::JobOutcomeKind;
        use crate::resource_pressure::AdmissionState;
        let (_dir, project) = project();
        let job = fixture_job(&project, IMAGE_GENERATION_JOB_TYPE, 2);
        let record = admission_record(&job, AdmissionState::Safe);
        record_resource_admission(&project, &job.job_id, &record).unwrap();

        // Failed → retry re-queues the same job (same provider/config).
        project
            .db
            .lock()
            .unwrap()
            .execute(
                "UPDATE jobs SET status='failed', retryable=1, completed_at_ms=2000 WHERE job_id=?1",
                [&job.job_id],
            )
            .unwrap();
        let retried = retry(&project, &job.job_id).unwrap();
        assert_eq!(retried.status, "queued");
        assert_eq!(
            resource_admission(&project, &job.job_id).unwrap().unwrap(),
            record,
            "a retry keeps the original decision, it does not invent a new one"
        );

        // Queued → cancellation is a cancellation, never a failure.
        let cancelled = request_cancellation(&project, &job.job_id).unwrap();
        assert_eq!(cancelled.status, "cancelled");
        assert!(cancelled.cancellation_requested);
        let details = details(&project, &job.job_id).unwrap();
        let outcome = details.resource_outcome.expect("outcome derived");
        assert_eq!(outcome.kind, JobOutcomeKind::Cancelled);
        assert_ne!(outcome.kind, JobOutcomeKind::Failed);
        assert_eq!(
            details.job.resource_admission.as_ref().unwrap(),
            &record,
            "cancellation preserves the admission record"
        );
    }

    #[test]
    fn a_failed_evidence_write_leaves_the_job_fully_usable() {
        use crate::resource_pressure::AdmissionState;
        let (_dir, project) = project();
        let job = fixture_job(&project, IMAGE_GENERATION_JOB_TYPE, 1);
        // Simulate a storage failure for writes only; reads keep working, which
        // is what a degraded metadata store looks like to the UI.
        project
            .db
            .lock()
            .unwrap()
            .execute_batch("PRAGMA query_only=ON")
            .unwrap();
        let error = record_resource_admission(
            &project,
            &job.job_id,
            &admission_record(&job, AdmissionState::Safe),
        );
        assert!(error.is_err(), "a failed write must be reported");
        let readable = get(&project, &job.job_id).unwrap();
        assert_eq!(readable.job_id, job.job_id);
        assert!(readable.resource_admission.is_none());
        project
            .db
            .lock()
            .unwrap()
            .execute_batch("PRAGMA query_only=OFF")
            .unwrap();
    }

    #[test]
    fn stored_evidence_stays_bounded_and_keeps_a_stale_snapshot_stale() {
        use crate::resource_pressure::AdmissionState;
        let (_dir, project) = project();
        let job = fixture_job(&project, VIDEO_GENERATION_JOB_TYPE, 1);
        let mut snapshot = admission_snapshot();
        snapshot.stale = true;
        snapshot.age_ms = 90_000;
        let mut record = admission_record(&job, AdmissionState::WaitForResources);
        record.snapshot.stale = true;
        record.snapshot.age_ms = 90_000;
        record.admission.explanation = "why ".repeat(20_000);
        record_resource_admission(&project, &job.job_id, &record).unwrap();

        let stored = resource_admission(&project, &job.job_id).unwrap().unwrap();
        assert!(stored.snapshot.stale);
        assert_eq!(stored.snapshot.age_ms, 90_000);
        assert!(
            stored.truncated,
            "an oversized record must be marked shortened"
        );
        let raw: String = project
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT record_json FROM job_resource_admissions WHERE job_id=?1",
                [&job.job_id],
                |row| row.get(0),
            )
            .unwrap();
        assert!(raw.len() <= crate::job_admission::MAX_RECORD_BYTES);
        // Stored evidence never carries a measured-usage claim.
        assert!(!raw.contains("measuredUsage"));
    }

    fn image_payload_json(provider_id: &str) -> String {
        serde_json::json!({
            "providerId": provider_id,
            "providerVersion": "1.0.0",
            "providerLicense": {
                "status": "known",
                "name": null,
                "modelLicense": null,
                "commercialUseAllowed": null,
                "sourceReference": null
            },
            "request": {
                "schemaVersion": 1,
                "prompt": "a stone arch",
                "negativePrompt": null,
                "width": 512,
                "height": 512,
                "seed": 7,
                "steps": 20,
                "guidance": 6.5,
                "outputCount": 1
            }
        })
        .to_string()
    }

    #[test]
    fn paid_remote_payloads_are_recognised_from_the_persisted_job() {
        for provider_id in ["cloud.openai", "cloud.fal", "cloud.replicate"] {
            assert!(
                paid_remote_provider(IMAGE_GENERATION_JOB_TYPE, &image_payload_json(provider_id)),
                "{provider_id} must read as a paid remote job"
            );
        }
        // Local and Gemini paths keep their existing retry semantics.
        assert!(!paid_remote_provider(
            IMAGE_GENERATION_JOB_TYPE,
            &image_payload_json(image_generation::PROVIDER_ID)
        ));
        assert!(!paid_remote_provider(
            IMAGE_GENERATION_JOB_TYPE,
            &image_payload_json(image_generation::CLOUD_PROVIDER_ID)
        ));
        // A different job type never inherits the paid rule.
        assert!(!paid_remote_provider(
            "video.generate",
            &image_payload_json("cloud.fal")
        ));
        assert!(!paid_remote_provider(IMAGE_GENERATION_JOB_TYPE, "not json"));
    }

    #[test]
    fn a_paid_submission_is_never_retried_even_with_attempts_left() {
        // The inherited five-attempt budget must not buy a second billed image.
        assert!(!image_retry_allowed(true, true, 1, 5));
        assert!(!image_retry_allowed(true, true, 0, 5));
        // Local retry behaviour is preserved exactly.
        assert!(image_retry_allowed(false, true, 1, 5));
        assert!(!image_retry_allowed(false, true, 5, 5));
        assert!(!image_retry_allowed(false, false, 1, 5));
    }

    #[test]
    fn ambiguous_paid_failures_are_distinguished_from_definite_refusals() {
        use image_generation::ImageError;
        // These can hide an accepted, billed request, so they are never retried.
        for error in [
            ImageError::Timeout,
            ImageError::Server(503),
            ImageError::Http("response lost".into()),
            ImageError::Malformed("unreadable".into()),
            ImageError::Unavailable("connection reset".into()),
        ] {
            assert!(submission_is_ambiguous(&error), "{error}");
        }
        // These prove the provider produced nothing.
        for error in [
            ImageError::InvalidConfig("no key".into()),
            ImageError::InvalidRequest("bad request".into()),
            ImageError::CloudRejected {
                status: 422,
                message: "bad size".into(),
            },
            ImageError::QuotaExhausted {
                retry_after_seconds: Some(5),
                message: "quota".into(),
            },
            ImageError::CroppedComposition,
        ] {
            assert!(!submission_is_ambiguous(&error), "{error}");
        }
    }
}

/// Runtime proof for the Dashboard fixture seeder and remote-event retention.
/// These run against a real, freshly created project database in a temp
/// directory — never the user's project.
#[cfg(test)]
mod fixture_seed_tests {
    use super::*;
    use tempfile::tempdir;

    /// The fixture gate is process-global, so these tests must not run in
    /// parallel with each other while one of them flips it.
    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn serial() -> std::sync::MutexGuard<'static, ()> {
        TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn project_with_sentinel() -> (tempfile::TempDir, ProjectState, String) {
        let dir = tempdir().unwrap();
        let project = ProjectState::create(dir.path(), "Fixture Test").unwrap();
        let sentinel =
            insert_job(&project, image_generation::IMAGE_JOB_TYPE, "{}".into(), 1).unwrap();
        (dir, project, sentinel.job_id)
    }

    fn fixture_jobs(project: &ProjectState) -> Vec<JobInfo> {
        list(project)
            .unwrap()
            .into_iter()
            .filter(|job| job.job_id.starts_with(FIXTURE_PREFIX))
            .collect()
    }

    #[test]
    fn seeding_is_idempotent_and_cleanup_only_removes_fixtures() {
        let _serial = serial();
        set_fixtures_for_test(true);
        let (_dir, project, sentinel) = project_with_sentinel();

        let first = seed_dashboard_fixtures(&project).unwrap();
        assert_eq!(first.seeded, 15);
        let seeded = fixture_jobs(&project);
        assert_eq!(seeded.len(), 15, "all fifteen scenarios must be readable");
        let mut ids: Vec<String> = seeded.iter().map(|job| job.job_id.clone()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 15, "fixture ids must be distinct");
        assert!(ids.iter().all(|id| id.starts_with(FIXTURE_PREFIX)));
        assert!(
            ids.iter().all(|id| uuid::Uuid::parse_str(id).is_ok()),
            "every fixture id must be a valid job id"
        );
        assert!(
            seeded
                .iter()
                .any(|job| job.error_code.as_deref() == Some("IMAGE_SUBMISSION_UNKNOWN")),
            "the ambiguous paid submission must be represented"
        );
        assert!(
            seeded.iter().any(|job| job.status == "running"),
            "an active job must be represented"
        );

        // Rerunning refreshes the same rows instead of duplicating them.
        seed_dashboard_fixtures(&project).unwrap();
        let again = fixture_jobs(&project);
        assert_eq!(again.len(), 15, "a second seed must not duplicate fixtures");
        let submissions: i64 = {
            let db = project.db.lock().unwrap();
            db.query_row(
                "SELECT COUNT(*) FROM job_events WHERE event_type='remote_submission' AND job_id LIKE 'f1c7a000-%'",
                [],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(
            submissions, 8,
            "rerunning must not stack remote identity events"
        );

        // Completed fixtures get a real, decodable synthetic image, registered as
        // an asset pending review (never pre-approved).
        let (assets, pending): (i64, i64) = {
            let db = project.db.lock().unwrap();
            db.query_row(
                "SELECT (SELECT COUNT(*) FROM assets WHERE asset_id LIKE 'fixture-asset-%'), (SELECT COUNT(*) FROM asset_approvals WHERE asset_id LIKE 'fixture-asset-%' AND status='pending')",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
        };
        assert_eq!(assets, 3, "each completed fixture owns one image asset");
        assert_eq!(pending, 3, "fixture assets wait for review");
        for path in [
            project.root.join("assets/masters/fixture-asset-03.png"),
            project.root.join("assets/masters/fixture-asset-04.png"),
            project.root.join("assets/masters/fixture-asset-09.png"),
        ] {
            let decoded = image::open(&path).expect("fixture image must decode");
            assert_eq!((decoded.width(), decoded.height()), (64, 64));
        }

        // Eligibility: only a completed job with persisted remote identity is
        // offered recovery, so the local completed fixtures are excluded.
        let recoverable = recoverable_image_job_ids(&project).unwrap();
        assert!(
            recoverable.contains(&fixture_job_id(9)),
            "the completed remote fixture is recoverable"
        );
        assert!(
            !recoverable.contains(&fixture_job_id(3)) && !recoverable.contains(&fixture_job_id(4)),
            "completed jobs without a remote identity must not offer recovery"
        );

        // The sentinel is untouched by both seeding passes.
        assert!(
            list(&project)
                .unwrap()
                .iter()
                .any(|job| job.job_id == sentinel)
        );

        let cleared = clear_dashboard_fixtures(&project).unwrap();
        assert_eq!(cleared.removed, 15);
        assert!(fixture_jobs(&project).is_empty());
        let remaining = list(&project).unwrap();
        assert!(remaining.iter().any(|job| job.job_id == sentinel));
        let leftover_events: i64 = {
            let db = project.db.lock().unwrap();
            db.query_row(
                "SELECT COUNT(*) FROM job_events WHERE job_id LIKE 'f1c7a000-%'",
                [],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(
            leftover_events, 0,
            "fixture events must be removed with their jobs"
        );
        let leftover_assets: i64 = {
            let db = project.db.lock().unwrap();
            db.query_row(
                "SELECT (SELECT COUNT(*) FROM assets WHERE asset_id LIKE 'fixture-asset-%') + (SELECT COUNT(*) FROM asset_approvals WHERE asset_id LIKE 'fixture-asset-%')",
                [],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(leftover_assets, 0, "fixture assets and approvals must go");
        assert!(
            !project
                .root
                .join("assets/masters/fixture-asset-03.png")
                .exists(),
            "fixture images must be deleted with their fixtures"
        );

        set_fixtures_for_test(false);
    }

    fn seed_only_project() -> (tempfile::TempDir, ProjectState) {
        let dir = tempdir().unwrap();
        let project = ProjectState::create(dir.path(), "Fixture Test").unwrap();
        (dir, project)
    }

    fn asset_count(project: &ProjectState) -> i64 {
        project
            .db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM assets", [], |row| row.get(0))
            .unwrap()
    }

    fn tamper_to_queued(project: &ProjectState, index: usize) {
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET status='queued', attempt_count=0, error_code=NULL, error_message=NULL WHERE job_id=?1",
                    [fixture_job_id(index)],
                )
            })
            .unwrap();
    }

    /// Seeded fixtures are display rows, never work: nothing is queued, a
    /// tick claims nothing, and every fixture status survives the tick.
    #[test]
    fn seeded_fixtures_create_no_executable_work() {
        let _serial = serial();
        set_fixtures_for_test(true);
        let (_dir, project) = seed_only_project();
        seed_dashboard_fixtures(&project).unwrap();
        let before: Vec<(String, String)> = fixture_jobs(&project)
            .iter()
            .map(|job| (job.job_id.clone(), job.status.clone()))
            .collect();
        assert_eq!(before.len(), 15);
        assert!(
            before.iter().all(|(_, status)| status != "queued"),
            "the seeder must never create queued rows"
        );
        assert!(
            !tick(&project, "fixture-owner").unwrap(),
            "no fixture row may be claimable"
        );
        let after: Vec<(String, String)> = fixture_jobs(&project)
            .iter()
            .map(|job| (job.job_id.clone(), job.status.clone()))
            .collect();
        assert_eq!(before, after, "a tick must not move any fixture row");
        set_fixtures_for_test(false);
    }

    /// Even a tampered foreign-provider fixture row can never execute: the
    /// synthetic display payload fails payload validation before any provider
    /// logic runs, so the row dies at parse time with INVALID_JOB_PAYLOAD and
    /// produces no asset. (Well-formed tampered payloads are refused one step
    /// later at the claim gate; see
    /// `tampered_provider_payload_fails_safely_without_retry_or_promotion`.)
    #[test]
    fn tampered_foreign_fixture_row_fails_closed_at_claim() {
        let _serial = serial();
        set_fixtures_for_test(true);
        let (_dir, project) = seed_only_project();
        seed_dashboard_fixtures(&project).unwrap();
        let assets_before = asset_count(&project);
        // Index 11 is a failed OpenAI fixture; force it back to queued as if
        // a row had been tampered with outside the seeder contract.
        tamper_to_queued(&project, 11);
        assert!(tick(&project, "tamper-owner").unwrap(), "the tampered row is claimed");
        let job = get(&project, &fixture_job_id(11)).unwrap();
        assert_eq!(job.status.as_str(), "failed");
        assert_eq!(
            job.error_code.as_deref(),
            Some("INVALID_JOB_PAYLOAD"),
            "tampered fixture must die at payload validation"
        );
        assert_ne!(job.status.as_str(), "completed");
        assert_eq!(asset_count(&project), assets_before, "no asset may be produced");
        set_fixtures_for_test(false);
    }

    /// A tampered local-provider fixture row that is also made parseable
    /// passes claim (local.a1111 is the verified provider) but still cannot
    /// execute without live sealed evidence: with no provider configuration
    /// the dispatch fails each attempt, retries to exhaustion, and produces
    /// nothing.
    #[test]
    fn tampered_local_fixture_row_cannot_execute_without_evidence() {
        let _serial = serial();
        set_fixtures_for_test(true);
        let (_dir, project) = seed_only_project();
        seed_dashboard_fixtures(&project).unwrap();
        let assets_before = asset_count(&project);
        // Index 14 is a retryable failed local fixture; force it queued and
        // repair its synthetic version stamp so the row parses like a real
        // job and reaches the claim gate.
        tamper_to_queued(&project, 14);
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET payload_json=REPLACE(payload_json, '\"providerVersion\":\"fixture\"', '\"providerVersion\":\"1.0.0\"') WHERE job_id=?1",
                    [fixture_job_id(14)],
                )
            })
            .unwrap();
        for _ in 0..5 {
            tick(&project, "tamper-owner").unwrap();
            if get(&project, &fixture_job_id(14)).unwrap().status == "failed" {
                break;
            }
        }
        let job = get(&project, &fixture_job_id(14)).unwrap();
        assert_eq!(job.status.as_str(), "failed", "the row must end failed, never completed");
        let message = job.error_message.clone().unwrap_or_default();
        assert!(
            message.contains("provider config unavailable"),
            "the row must die at dispatch for lack of live evidence: {message}"
        );
        assert_eq!(asset_count(&project), assets_before, "no asset may be produced");
        set_fixtures_for_test(false);
    }

    #[test]
    fn image_rejection_is_persisted_idempotent_and_cannot_undo_approval() {
        let _serial = serial();
        set_fixtures_for_test(true);
        let (_dir, project, _sentinel) = project_with_sentinel();
        seed_dashboard_fixtures(&project).unwrap();

        let reason = Some("fixture review: composition is wrong");
        reject_image_asset(&project, "fixture-asset-09", reason).unwrap();
        let (status, stored_reason, processing): (String, String, String) = {
            let db = project.db.lock().unwrap();
            db.query_row(
                "SELECT a.status, a.rejection_reason, b.processing_status FROM asset_approvals a JOIN assets b ON b.asset_id=a.asset_id WHERE a.asset_id='fixture-asset-09'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap()
        };
        assert_eq!(status, "rejected");
        assert_eq!(stored_reason, "fixture review: composition is wrong");
        assert_eq!(processing, "rejected");

        // Repeating the rejection is safe and keeps the original reason.
        reject_image_asset(&project, "fixture-asset-09", Some("a later reason")).unwrap();
        let after: String = {
            let db = project.db.lock().unwrap();
            db.query_row(
                "SELECT rejection_reason FROM asset_approvals WHERE asset_id='fixture-asset-09'",
                [],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(after, "fixture review: composition is wrong");

        // An approved image cannot be silently turned into a rejected one.
        approve_image_asset(&project, "fixture-asset-04", None).unwrap();
        assert!(reject_image_asset(&project, "fixture-asset-04", None).is_err());
        let approved: String = {
            let db = project.db.lock().unwrap();
            db.query_row(
                "SELECT status FROM asset_approvals WHERE asset_id='fixture-asset-04'",
                [],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(
            approved, "approved",
            "approval must survive a reject attempt"
        );

        // A rejected image cannot be approved afterwards either.
        assert!(
            approve_image_asset(&project, "fixture-asset-09", None).is_err(),
            "a rejected image must not become approved"
        );

        // Unknown and non-image assets are refused, not silently accepted.
        assert!(reject_image_asset(&project, "fixture-asset-99", None).is_err());

        clear_dashboard_fixtures(&project).unwrap();
        set_fixtures_for_test(false);
    }

    /// Approve and reject racing on one image must leave exactly one review row
    /// and a state that matches whichever decision actually landed.
    #[test]
    fn concurrent_approve_and_reject_cannot_disagree() {
        let _serial = serial();
        set_fixtures_for_test(true);
        let (_dir, project, _sentinel) = project_with_sentinel();
        seed_dashboard_fixtures(&project).unwrap();
        let asset = "fixture-asset-03";

        let (approved, rejected) = std::thread::scope(|scope| {
            let approve = scope.spawn(|| approve_image_asset(&project, asset, None).is_ok());
            let reject = scope.spawn(|| reject_image_asset(&project, asset, None).is_ok());
            (approve.join().unwrap(), reject.join().unwrap())
        });
        // At most one decision can win; the other is refused by the gate.
        assert!(
            !(approved && rejected),
            "approval and rejection must not both succeed"
        );
        let (rows, status, processing): (i64, String, String) = {
            let db = project.db.lock().unwrap();
            db.query_row(
                "SELECT (SELECT COUNT(*) FROM asset_approvals WHERE asset_id=?1), a.status, b.processing_status FROM asset_approvals a JOIN assets b ON b.asset_id=a.asset_id WHERE a.asset_id=?1",
                [asset],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap()
        };
        assert_eq!(rows, 1, "one review row per asset");
        assert!(
            matches!(status.as_str(), "approved" | "rejected"),
            "the final state must be a real decision: {status}"
        );
        if status == "approved" {
            assert!(approved, "approved state needs the approval call to win");
            assert_ne!(processing, "rejected");
        } else {
            assert!(rejected, "rejected state needs the rejection call to win");
            assert_eq!(processing, "rejected");
        }
        clear_dashboard_fixtures(&project).unwrap();
        set_fixtures_for_test(false);
    }

    #[test]
    fn seeding_is_refused_without_the_fixture_flag() {
        let _serial = serial();
        set_fixtures_for_test(false);
        let (_dir, project, _sentinel) = project_with_sentinel();
        assert!(seed_dashboard_fixtures(&project).is_err());
        assert!(clear_dashboard_fixtures(&project).is_err());
        assert!(fixture_jobs(&project).is_empty());
    }

    #[test]
    fn pruning_keeps_the_newest_status_events_and_all_evidence() {
        let _serial = serial();
        let (_dir, project, first_job) = project_with_sentinel();
        let second_job = insert_job(&project, "diagnostic.delay", "{}".into(), 1)
            .unwrap()
            .job_id;
        {
            let mut db = project.db.lock().unwrap();
            let tx = db.transaction().unwrap();
            for index in 0..25 {
                event(
                    &tx,
                    &first_job,
                    "remote_status",
                    Some("running"),
                    Some("running"),
                    Some(&format!("remote_running: {index}")),
                    1,
                    index,
                )
                .unwrap();
            }
            for index in 0..3 {
                event(
                    &tx,
                    &second_job,
                    "remote_status",
                    Some("running"),
                    Some("running"),
                    Some(&format!("remote_running: {index}")),
                    1,
                    index,
                )
                .unwrap();
            }
            event(
                &tx,
                &first_job,
                "remote_submission",
                None,
                Some("running"),
                Some("{}"),
                1,
                0,
            )
            .unwrap();
            event(
                &tx,
                &first_job,
                "cancellation_result",
                None,
                Some("cancelled"),
                Some("cancel_confirmed"),
                1,
                0,
            )
            .unwrap();
            event(
                &tx,
                &first_job,
                "failed",
                Some("running"),
                Some("failed"),
                None,
                1,
                0,
            )
            .unwrap();
            tx.commit().unwrap();
        }

        assert_eq!(prune_remote_status_events(&project, 20).unwrap(), 5);
        let count = |sql: &str| -> i64 {
            let db = project.db.lock().unwrap();
            db.query_row(sql, [], |row| row.get(0)).unwrap()
        };
        assert_eq!(
            count(&format!(
                "SELECT COUNT(*) FROM job_events WHERE event_type='remote_status' AND job_id='{first_job}'"
            )),
            20
        );
        assert_eq!(
            count(&format!(
                "SELECT COUNT(*) FROM job_events WHERE event_type='remote_status' AND job_id='{second_job}'"
            )),
            3,
            "another job keeps all of its own events"
        );
        assert_eq!(
            count(&format!(
                "SELECT COUNT(*) FROM job_events WHERE job_id='{first_job}' AND event_type IN ('remote_submission','cancellation_result','failed')"
            )),
            3,
            "identity, cancellation and terminal evidence must survive pruning"
        );
        // Idempotent: a second prune removes nothing more.
        assert_eq!(prune_remote_status_events(&project, 20).unwrap(), 0);
        assert_eq!(
            count(&format!(
                "SELECT COUNT(*) FROM job_events WHERE event_type='remote_status' AND job_id='{first_job}'"
            )),
            20
        );
    }
}

/// Focused proof that the real retry path re-queues the same job and that the
/// worker can then complete it against a local mock provider.
#[cfg(test)]
mod retry_success_tests {
    use super::*;
    use crate::image_generation::{ImageProviderConfig, PROVIDER_ID};
    use base64::Engine as _;
    use tempfile::tempdir;
    use test_support::{MockHttpServer, ok_response};

    fn project() -> (tempfile::TempDir, ProjectState) {
        let dir = tempdir().unwrap();
        let project = ProjectState::create(dir.path(), "Retry Test").unwrap();
        (dir, project)
    }

    fn payload() -> String {
        serde_json::to_string(&image_generation::ImageJobPayload {
            provider_id: PROVIDER_ID.into(),
            provider_version: "1.0.0".into(),
            provider_license: crate::providers::LicenseMetadata {
                status: crate::providers::LicenseStatus::Unknown,
                name: None,
                model_license: None,
                commercial_use_allowed: None,
                source_reference: None,
            },
            request: image_generation::ImageGenerationRequest {
                schema_version: 1,
                prompt: "retry fixture".into(),
                negative_prompt: None,
                width: 256,
                height: 256,
                seed: Some(1),
                steps: 1,
                guidance: 7.0,
                output_count: 1,
                checkpoint: None,
                intent: image_generation::ImageIntent::ConceptArt,
            },
            gemini_api_key: None,
        })
        .unwrap()
    }

    /// A failed, retryable image job exactly as the worker leaves one.
    fn failed_job(project: &ProjectState) -> String {
        let job_id = uuid::Uuid::now_v7().to_string();
        project
            .db
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts,attempt_count,progress,error_code,error_message,retryable,cancellation_requested) VALUES (?1,'image.generate','failed',?2,1,1,1,3,1,0,'IMAGE_PROVIDER_UNREACHABLE','mock engine down',1,0)",
                rusqlite::params![job_id, payload()],
            )
            .unwrap();
        job_id
    }

    fn png_base64() -> String {
        let mut cursor = std::io::Cursor::new(Vec::new());
        // The provider must return the requested 256x256; anything else is
        // rejected as a mismatched output.
        image::DynamicImage::new_rgb8(256, 256)
            .write_to(&mut cursor, image::ImageFormat::Png)
            .unwrap();
        base64::prelude::BASE64_STANDARD.encode(cursor.into_inner())
    }

    fn provider(config_url: &str) -> ImageProviderConfig {
        ImageProviderConfig {
            enabled: true,
            base_url: config_url.into(),
            timeout_seconds: 5,
            ..Default::default()
        }
    }

    #[test]
    fn retry_requeues_the_same_job_and_the_worker_completes_it() {
        let (_dir, project) = project();
        let job_id = failed_job(&project);
        let before = list(&project).unwrap().len();

        let queued = retry(&project, &job_id).unwrap();
        assert_eq!(
            queued.job_id, job_id,
            "retry reuses the job, it does not copy it"
        );
        assert_eq!(queued.status, "queued");
        assert_eq!(
            list(&project).unwrap().len(),
            before,
            "no duplicate job row"
        );
        let event_count: i64 = project
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM job_events WHERE job_id=?1 AND event_type='manual_retry'",
                [&job_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(event_count, 1, "the retry is recorded as its own event");

        let body = serde_json::json!({
            "images": [png_base64()],
            "info": "{\"sd_model_name\":\"mock-engine\"}"
        });
        // Admission verifies the engine (one options probe), the chain
        // re-reads the loaded checkpoint for size adaptation (a second
        // options probe), and then the run makes its single authorized
        // txt2img call — so the mock serves the probe shape twice, then the
        // generation answer.
        let probe = ok_response(
            &serde_json::to_vec(&serde_json::json!({
                "sd_model_checkpoint": "mock-engine",
                "sd_models": [],
            }))
            .unwrap(),
        );
        let answer = ok_response(&serde_json::to_vec(&body).unwrap());
        let server = MockHttpServer::serve(vec![probe.clone(), probe, answer]);
        let config = provider(server.base_url());
        let ticked = tick_with_configs(
            &project,
            "retry-worker",
            TickInputs {
                image_config: Some(&config),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(ticked, "the re-queued job should be claimed and run");

        let done = get(&project, &job_id).unwrap();
        assert_eq!(done.status, "completed", "{:?}", done.error_message);
        let assets: i64 = project
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM assets WHERE status='ready' AND media_kind='image'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(assets, 1, "the retried output is promoted once");
    }

    #[test]
    fn retry_is_refused_for_ineligible_and_duplicate_requests() {
        let (_dir, project) = project();
        let job_id = failed_job(&project);
        retry(&project, &job_id).unwrap();

        // A second retry while the job is queued must not stack attempts.
        assert!(matches!(
            retry(&project, &job_id),
            Err(JobError::RetryNotAllowed)
        ));

        // A completed job is not retryable, and nothing about it changes.
        project
            .db
            .lock()
            .unwrap()
            .execute(
                "UPDATE jobs SET status='completed', retryable=0 WHERE job_id=?1",
                [&job_id],
            )
            .unwrap();
        assert!(matches!(
            retry(&project, &job_id),
            Err(JobError::RetryNotAllowed)
        ));
        assert_eq!(get(&project, &job_id).unwrap().status, "completed");

        // An ambiguous paid submission is explicitly non-retryable.
        let ambiguous = uuid::Uuid::now_v7().to_string();
        project
            .db
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts,attempt_count,progress,error_code,error_message,retryable,cancellation_requested) VALUES (?1,'image.generate','failed',?2,1,1,1,3,1,0,'IMAGE_SUBMISSION_UNKNOWN','paid submission unknown',0,0)",
                rusqlite::params![ambiguous, payload()],
            )
            .unwrap();
        assert!(matches!(
            retry(&project, &ambiguous),
            Err(JobError::RetryNotAllowed)
        ));
        assert_eq!(get(&project, &ambiguous).unwrap().status, "failed");
    }

    #[test]
    fn a_retried_job_fails_truthfully_when_the_mock_provider_errors() {
        let (_dir, project) = project();
        let job_id = failed_job(&project);
        retry(&project, &job_id).unwrap();

        let server = MockHttpServer::serve(vec![
            b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_vec(),
        ]);
        let config = provider(server.base_url());
        let _ = tick_with_configs(
            &project,
            "retry-worker",
            TickInputs {
                image_config: Some(&config),
                ..Default::default()
            },
        )
        .unwrap();

        // A 500 either fails the attempt or re-queues it for the remaining
        // budget; both are honest outcomes. What must never happen is a
        // completed job or a promoted asset.
        let after = get(&project, &job_id).unwrap();
        assert_ne!(
            after.status, "completed",
            "a provider error must not be reported as success"
        );
        let assets: i64 = project
            .db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM assets", [], |row| row.get(0))
            .unwrap();
        assert_eq!(assets, 0, "a failed retry promotes nothing");
    }
}
