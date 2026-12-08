//! Sequential pipeline orchestration — the automatic A1111 → Hunyuan3D →
//! Blender → game-engine lifecycle with human approval checkpoints.
//!
//! What this module owns: the persistent, recoverable pipeline state machine.
//! One pipeline row per run, state transitions recorded as events, stage
//! linkage (job ids, asset ids, checksums) stored on the row so a restart can
//! never lose track of what ran or what was approved.
//!
//! What it does NOT own: provider execution. Jobs are still created through
//! the canonical `jobs::` creators with their sealed admission, engines are
//! still started/stopped through `RuntimeManager`, approvals still go through
//! the existing `approve_*` commands, and delivery still goes through
//! `asset_delivery`. This module decides and verifies; the Tauri command layer
//! (`pipeline_tick`) executes one decided action at a time.
//!
//! The core decision function [`decide`] is pure over [`StageFacts`]: the
//! command layer assembles facts from real sources (RuntimeManager states,
//! job rows, VRAM snapshot, port probes, PID checks, approval reads) and
//! `decide` says what may happen next. Tests drive `decide` with fake facts —
//! no production path into a fake, and no live engine needed for the tests.
//!
//! Admission order enforced for every provider stage (A–H of the master
//! task): previous stage completed → output independently validated → job,
//! asset and provenance persisted and read back with checksum match → previous
//! provider stopped through its owner with PID exit + port closure + VRAM
//! recovery verified → only then may the next provider start. Any violation
//! blocks downstream stages: no silent skip, no mock, no auto-approval.

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use crate::project::ProjectState;

/// Mandatory live-test admission floor: at least 3500 MiB free VRAM before
/// each heavy provider startup and again before inference. Never lowered
/// here. Kept as a literal (mirroring the canonical Hunyuan preflight
/// floor) so this module depends only on committed code.
pub const PIPELINE_VRAM_FLOOR_MIB: u64 = 3500;

/// Ports the pipeline must prove closed before admitting the next provider.
pub const A1111_PORT: u16 = 7860;
pub const HUNYUAN_PORT: u16 = 8081;

/// All pipeline states. The exact required vocabulary: every provider stage
/// passes through starting/generating/validating/persisting/stopping, the two
/// human gates are waiting states with all heavy providers stopped, and
/// failure modes distinguish terminal failure from recoverable blockage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PipelineState {
    Idle,
    ImageStarting,
    ImageGenerating,
    ImageValidating,
    ImagePersisting,
    ImageStopping,
    AwaitingImageApproval,
    HunyuanStarting,
    HunyuanGenerating,
    HunyuanValidating,
    HunyuanPersisting,
    HunyuanStopping,
    BlenderStarting,
    BlenderProcessing,
    BlenderValidating,
    BlenderPersisting,
    BlenderStopping,
    Awaiting3dApproval,
    DeploymentStarting,
    Deploying,
    DeploymentValidating,
    Completed,
    Failed,
    Blocked,
    Cancelling,
    Cancelled,
}

impl PipelineState {
    pub fn as_str(self) -> &'static str {
        match self {
            PipelineState::Idle => "idle",
            PipelineState::ImageStarting => "image_starting",
            PipelineState::ImageGenerating => "image_generating",
            PipelineState::ImageValidating => "image_validating",
            PipelineState::ImagePersisting => "image_persisting",
            PipelineState::ImageStopping => "image_stopping",
            PipelineState::AwaitingImageApproval => "awaiting_image_approval",
            PipelineState::HunyuanStarting => "hunyuan_starting",
            PipelineState::HunyuanGenerating => "hunyuan_generating",
            PipelineState::HunyuanValidating => "hunyuan_validating",
            PipelineState::HunyuanPersisting => "hunyuan_persisting",
            PipelineState::HunyuanStopping => "hunyuan_stopping",
            PipelineState::BlenderStarting => "blender_starting",
            PipelineState::BlenderProcessing => "blender_processing",
            PipelineState::BlenderValidating => "blender_validating",
            PipelineState::BlenderPersisting => "blender_persisting",
            PipelineState::BlenderStopping => "blender_stopping",
            PipelineState::Awaiting3dApproval => "awaiting_3d_approval",
            PipelineState::DeploymentStarting => "deployment_starting",
            PipelineState::Deploying => "deploying",
            PipelineState::DeploymentValidating => "deployment_validating",
            PipelineState::Completed => "completed",
            PipelineState::Failed => "failed",
            PipelineState::Blocked => "blocked",
            PipelineState::Cancelling => "cancelling",
            PipelineState::Cancelled => "cancelled",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "idle" => Some(PipelineState::Idle),
            "image_starting" => Some(PipelineState::ImageStarting),
            "image_generating" => Some(PipelineState::ImageGenerating),
            "image_validating" => Some(PipelineState::ImageValidating),
            "image_persisting" => Some(PipelineState::ImagePersisting),
            "image_stopping" => Some(PipelineState::ImageStopping),
            "awaiting_image_approval" => Some(PipelineState::AwaitingImageApproval),
            "hunyuan_starting" => Some(PipelineState::HunyuanStarting),
            "hunyuan_generating" => Some(PipelineState::HunyuanGenerating),
            "hunyuan_validating" => Some(PipelineState::HunyuanValidating),
            "hunyuan_persisting" => Some(PipelineState::HunyuanPersisting),
            "hunyuan_stopping" => Some(PipelineState::HunyuanStopping),
            "blender_starting" => Some(PipelineState::BlenderStarting),
            "blender_processing" => Some(PipelineState::BlenderProcessing),
            "blender_validating" => Some(PipelineState::BlenderValidating),
            "blender_persisting" => Some(PipelineState::BlenderPersisting),
            "blender_stopping" => Some(PipelineState::BlenderStopping),
            "awaiting_3d_approval" => Some(PipelineState::Awaiting3dApproval),
            "deployment_starting" => Some(PipelineState::DeploymentStarting),
            "deploying" => Some(PipelineState::Deploying),
            "deployment_validating" => Some(PipelineState::DeploymentValidating),
            "completed" => Some(PipelineState::Completed),
            "failed" => Some(PipelineState::Failed),
            "blocked" => Some(PipelineState::Blocked),
            "cancelling" => Some(PipelineState::Cancelling),
            "cancelled" => Some(PipelineState::Cancelled),
            _ => None,
        }
    }

    /// Terminal states: the pipeline will never leave them via tick.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            PipelineState::Completed
                | PipelineState::Failed
                | PipelineState::Blocked
                | PipelineState::Cancelled
        )
    }

    /// Human-gate waiting states: every heavy provider must be stopped while
    /// the pipeline sits here, and a restart must preserve the wait without
    /// launching anything.
    pub fn is_waiting(self) -> bool {
        matches!(
            self,
            PipelineState::AwaitingImageApproval | PipelineState::Awaiting3dApproval
        )
    }

    /// In-flight work states: if the app restarts while in one of these with
    /// no live job and no live owned provider process, recovery must block
    /// rather than resume or auto-start anything.
    pub fn is_inflight(self) -> bool {
        matches!(
            self,
            PipelineState::ImageStarting
                | PipelineState::ImageGenerating
                | PipelineState::ImageValidating
                | PipelineState::ImagePersisting
                | PipelineState::ImageStopping
                | PipelineState::HunyuanStarting
                | PipelineState::HunyuanGenerating
                | PipelineState::HunyuanValidating
                | PipelineState::HunyuanPersisting
                | PipelineState::HunyuanStopping
                | PipelineState::BlenderStarting
                | PipelineState::BlenderProcessing
                | PipelineState::BlenderValidating
                | PipelineState::BlenderPersisting
                | PipelineState::BlenderStopping
                | PipelineState::DeploymentStarting
                | PipelineState::Deploying
                | PipelineState::DeploymentValidating
                | PipelineState::Cancelling
        )
    }
}

/// What the pipeline was asked to build. Bound at start; the tick executor
/// uses exactly these parameters for every stage job, so a run cannot drift.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PipelineSpec {
    #[serde(default = "default_image_prompt")]
    pub image_prompt: String,
    #[serde(default)]
    pub image_negative_prompt: String,
    #[serde(default = "default_image_size")]
    pub image_width: u32,
    #[serde(default = "default_image_size")]
    pub image_height: u32,
    #[serde(default = "default_image_steps")]
    pub image_steps: u32,
    #[serde(default = "default_image_seed")]
    pub image_seed: i64,
    #[serde(default = "default_hunyuan_quality")]
    pub hunyuan_quality: String,
    #[serde(default = "default_blender_profile")]
    pub blender_profile: String,
    #[serde(default = "default_blender_quality")]
    pub blender_quality: String,
    #[serde(default = "default_delivery_engine")]
    pub delivery_engine: String,
    #[serde(default)]
    pub unity_project_root: Option<String>,
    #[serde(default = "default_delivery_category")]
    pub delivery_category: String,
}

fn default_image_prompt() -> String {
    "a small red cube on a white background, simple flat lighting".to_string()
}
fn default_image_size() -> u32 {
    512
}
fn default_image_steps() -> u32 {
    12
}
fn default_image_seed() -> i64 {
    42
}
fn default_hunyuan_quality() -> String {
    "draft".to_string()
}
fn default_blender_profile() -> String {
    "generic".to_string()
}
fn default_blender_quality() -> String {
    "master".to_string()
}
fn default_delivery_engine() -> String {
    "unity".to_string()
}
fn default_delivery_category() -> String {
    "model3d".to_string()
}

impl Default for PipelineSpec {
    fn default() -> Self {
        Self {
            image_prompt: default_image_prompt(),
            image_negative_prompt: "blurry, watermark, distorted".to_string(),
            image_width: 512,
            image_height: 512,
            image_steps: 12,
            image_seed: 42,
            hunyuan_quality: default_hunyuan_quality(),
            blender_profile: default_blender_profile(),
            blender_quality: default_blender_quality(),
            delivery_engine: default_delivery_engine(),
            unity_project_root: None,
            delivery_category: default_delivery_category(),
        }
    }
}

impl PipelineSpec {
    pub fn validate(&self) -> Result<(), PipelineError> {
        if self.image_prompt.trim().is_empty() {
            return Err(PipelineError::InvalidSpec(
                "image_prompt must not be empty".into(),
            ));
        }
        if self.image_width == 0 || self.image_height == 0 {
            return Err(PipelineError::InvalidSpec(
                "image dimensions must be nonzero".into(),
            ));
        }
        if self.image_steps == 0 || self.image_steps > 150 {
            return Err(PipelineError::InvalidSpec(
                "image_steps must be within 1..=150".into(),
            ));
        }
        if !matches!(self.hunyuan_quality.as_str(), "draft" | "standard" | "high") {
            return Err(PipelineError::InvalidSpec(
                "hunyuan_quality must be draft, standard or high".into(),
            ));
        }
        if !matches!(self.blender_profile.as_str(), "generic" | "vehicle") {
            return Err(PipelineError::InvalidSpec(
                "blender_profile must be generic or vehicle".into(),
            ));
        }
        if !matches!(
            self.blender_quality.as_str(),
            "master" | "mobile_high" | "mobile_balanced" | "mobile_low"
        ) {
            return Err(PipelineError::InvalidSpec(
                "blender_quality must be master, mobile_high, mobile_balanced or mobile_low"
                    .into(),
            ));
        }
        if self.delivery_engine.trim().is_empty() {
            return Err(PipelineError::InvalidSpec(
                "delivery_engine must name the selected game engine".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Error)]
pub enum PipelineError {
    #[error("invalid pipeline spec: {0}")]
    InvalidSpec(String),
    #[error("a pipeline is already active: {0}")]
    AlreadyActive(String),
    #[error("no active pipeline")]
    NoActivePipeline,
    #[error("pipeline not found: {0}")]
    NotFound(String),
    #[error("illegal transition from {0} to {1}: {2}")]
    IllegalTransition(String, String, String),
    #[error("admission blocked: {0}")]
    Blocked(String),
    #[error("database error: {0}")]
    Database(String),
    #[error("validation error: {0}")]
    Validation(String),
}

/// One persisted pipeline run.
#[derive(Clone, Debug)]
pub struct PipelineRecord {
    pub pipeline_id: String,
    pub state: PipelineState,
    pub spec: PipelineSpec,
    pub image_job_id: Option<String>,
    pub image_asset_id: Option<String>,
    pub image_checksum: Option<String>,
    pub image_approval_at_ms: Option<i64>,
    pub hunyuan_job_id: Option<String>,
    pub model_asset_id: Option<String>,
    pub model_checksum: Option<String>,
    pub processing_job_id: Option<String>,
    pub processed_asset_id: Option<String>,
    pub processed_checksum: Option<String>,
    pub final_approval_at_ms: Option<i64>,
    pub delivery_id: Option<String>,
    pub delivery_engine: Option<String>,
    pub unity_project_root: Option<String>,
    pub failure_reason: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// What the UI (and the live-test driver) sees.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PipelineView {
    pub pipeline_id: String,
    pub state: String,
    pub terminal: bool,
    pub waiting_for_approval: Option<String>,
    pub created_at_ms: i64,
    pub image_approval_at_ms: Option<i64>,
    pub final_approval_at_ms: Option<i64>,
    pub delivery_engine: Option<String>,
    pub unity_project_root: Option<String>,
    pub image_job_id: Option<String>,
    pub image_asset_id: Option<String>,
    pub hunyuan_job_id: Option<String>,
    pub model_asset_id: Option<String>,
    pub processing_job_id: Option<String>,
    pub processed_asset_id: Option<String>,
    pub delivery_id: Option<String>,
    pub failure_reason: Option<String>,
    pub updated_at_ms: i64,
}

impl From<&PipelineRecord> for PipelineView {
    fn from(record: &PipelineRecord) -> Self {
        let waiting = if record.state.is_waiting() {
            match record.state {
                PipelineState::AwaitingImageApproval => Some("image".to_string()),
                _ => Some("final_3d".to_string()),
            }
        } else {
            None
        };
        Self {
            pipeline_id: record.pipeline_id.clone(),
            state: record.state.as_str().to_string(),
            terminal: record.state.is_terminal(),
            waiting_for_approval: waiting,
            image_approval_at_ms: record.image_approval_at_ms,
            final_approval_at_ms: record.final_approval_at_ms,
            delivery_engine: record.delivery_engine.clone(),
            unity_project_root: record.unity_project_root.clone(),
            created_at_ms: record.created_at_ms,
            image_job_id: record.image_job_id.clone(),
            image_asset_id: record.image_asset_id.clone(),
            hunyuan_job_id: record.hunyuan_job_id.clone(),
            model_asset_id: record.model_asset_id.clone(),
            processing_job_id: record.processing_job_id.clone(),
            processed_asset_id: record.processed_asset_id.clone(),
            delivery_id: record.delivery_id.clone(),
            failure_reason: record.failure_reason.clone(),
            updated_at_ms: record.updated_at_ms,
        }
    }
}

/// Observed facts about one long-running provider service.
#[derive(Clone, Debug, Default)]
pub struct EngineFacts {
    /// The provider's TCP port answers.
    pub port_open: bool,
    /// The PID RuntimeManager believes it owns (None = no owned process).
    pub pid: Option<u32>,
    /// Whether that PID is actually alive right now.
    pub pid_alive: bool,
    /// Whether the process was started by NEXORA (never touch others).
    pub owned_by_nexora: bool,
    /// The RuntimeManager status string (e.g. "ready", "starting", "stopped").
    pub status: String,
}

impl EngineFacts {
    /// True when nothing of this provider can still be running: no open port
    /// and no live owned process. Both halves must agree — a closed port with
    /// a live PID (or vice versa) is not quiesced.
    pub fn quiesced(&self) -> bool {
        !self.port_open && !self.pid_alive
    }
}

/// Observed facts about a pipeline job row.
#[derive(Clone, Debug)]
pub struct JobFacts {
    pub job_id: String,
    pub status: String,
    pub progress: u32,
}

/// Everything `decide` may look at. The command layer builds this from real
/// sources; tests build it by hand. Approval flags are read live from
/// `valid_asset_approvals` plus the checksum binding by the executor.
#[derive(Clone, Debug, Default)]
pub struct StageFacts {
    /// Free VRAM in MiB. None = unknown, which blocks — never assumed.
    pub vram_free_mib: Option<u64>,
    pub a1111: EngineFacts,
    pub hunyuan: EngineFacts,
    /// The pipeline's currently-tracked job, if any.
    pub job: Option<JobFacts>,
    /// Live image_handoff approval with matching bound checksum.
    pub image_approval_present: bool,
    /// Live model3d_final approval with matching bound checksum.
    pub final_approval_present: bool,
    /// An explicit, validated engine project target is configured.
    pub deployment_target_set: bool,
}

/// One atomic thing the tick executor may do next. The executor performs at
/// most one action per tick, then re-observes — so a decision can never
/// outrun reality.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PipelineDecision {
    CreateImageJob,
    ObserveJob,
    ValidateImageOutput,
    PersistImageReadback,
    StopEngine { engine: &'static str },
    WaitForApproval { gate: &'static str },
    AdmitHunyuan,
    CreateHunyuanJob,
    ValidateModelOutput,
    PersistModelReadback,
    AdmitBlender,
    CreateBlenderJob,
    ValidateProcessedOutput,
    PersistProcessedReadback,
    EnterFinalApproval,
    AdmitDeployment,
    CreateDelivery,
    ValidateDelivery,
    /// Terminal stage failure: evidence preserved, downstream blocked.
    Fail { reason: String },
    /// Recoverable blockage: the run parks in its current state with the
    /// reason recorded, and the next tick re-evaluates — nothing downstream
    /// runs. Block never transitions to a terminal state.
    Block { reason: String },
    /// Nothing to do (terminal states, cancelling handled by executor).
    Noop { reason: String },
}

/// The pure admission brain. Every provider-admitting decision requires the
/// full A–H chain to hold in the presented facts; anything else blocks.
pub fn decide(record: &PipelineRecord, facts: &StageFacts) -> PipelineDecision {
    // A second track must never overlap the first: while the pipeline owns a
    // live job, no new provider stage may be admitted.
    let job_live = facts
        .job
        .as_ref()
        .is_some_and(|job| matches!(job.status.as_str(), "queued" | "running"));

    match record.state {
        PipelineState::Idle => {
            if let Err(error) = vram_floor(facts) {
                return PipelineDecision::Block {
                    reason: error.to_string(),
                };
            }
            if job_live {
                return PipelineDecision::Block {
                    reason: "a pipeline job is already live — refusing to create a second"
                        .into(),
                };
            }
            PipelineDecision::CreateImageJob
        }
        PipelineState::ImageStarting | PipelineState::ImageGenerating => {
            observe_stage_job(facts, "image", PipelineDecision::ValidateImageOutput)
        }
        PipelineState::ImageValidating => PipelineDecision::ValidateImageOutput,
        PipelineState::ImagePersisting => PipelineDecision::PersistImageReadback,
        PipelineState::ImageStopping => {
            if facts.a1111.quiesced() {
                PipelineDecision::WaitForApproval { gate: "image" }
            } else {
                PipelineDecision::StopEngine {
                    engine: "automatic1111",
                }
            }
        }
        PipelineState::AwaitingImageApproval => {
            // The approval itself is checked by the executor against the live
            // database (valid_asset_approvals + checksum). Here: never admit
            // while A1111 could still be running, and never while a job lives.
            if !facts.a1111.quiesced() {
                return PipelineDecision::Block {
                    reason: "A1111 not quiesced while awaiting image approval — refusing hunyuan admission"
                        .into(),
                };
            }
            if job_live {
                return PipelineDecision::Block {
                    reason: "a pipeline job is still live — refusing hunyuan admission".into(),
                };
            }
            if !facts.image_approval_present {
                return PipelineDecision::WaitForApproval { gate: "image" };
            }
            PipelineDecision::AdmitHunyuan
        }
        PipelineState::HunyuanStarting => {
            // Belt and suspenders: even pre-creation, a resurrected A1111
            // blocks admission until quiesced again.
            if !facts.a1111.quiesced() {
                return PipelineDecision::Block {
                    reason: "A1111 became live before hunyuan admission — refusing to continue"
                        .into(),
                };
            }
            if facts
                .job
                .as_ref()
                .is_some_and(|job| matches!(job.status.as_str(), "queued" | "running"))
            {
                return PipelineDecision::Block {
                    reason: "a pipeline job is still live — refusing concurrent admission".into(),
                };
            }
            PipelineDecision::CreateHunyuanJob
        }
        PipelineState::HunyuanGenerating => {
            if !facts.a1111.quiesced() {
                return PipelineDecision::Block {
                    reason: "A1111 became live during the hunyuan stage — refusing to continue"
                        .into(),
                };
            }
            observe_stage_job(facts, "hunyuan", PipelineDecision::ValidateModelOutput)
        }
        PipelineState::HunyuanValidating => PipelineDecision::ValidateModelOutput,
        PipelineState::HunyuanPersisting => PipelineDecision::PersistModelReadback,
        PipelineState::HunyuanStopping => {
            if facts.hunyuan.quiesced() {
                PipelineDecision::AdmitBlender
            } else {
                PipelineDecision::StopEngine { engine: "hunyuan3d" }
            }
        }
        PipelineState::BlenderStarting => PipelineDecision::CreateBlenderJob,
        PipelineState::BlenderProcessing => {
            if !facts.hunyuan.quiesced() {
                return PipelineDecision::Block {
                    reason: "Hunyuan3D still live during the blender stage — refusing to continue"
                        .into(),
                };
            }
            observe_stage_job(
                facts,
                "blender",
                PipelineDecision::ValidateProcessedOutput,
            )
        }
        PipelineState::BlenderValidating => PipelineDecision::ValidateProcessedOutput,
        PipelineState::BlenderPersisting => PipelineDecision::PersistProcessedReadback,
        PipelineState::BlenderStopping => {
            // Blender runs as a short-lived child inside its worker, not as a
            // RuntimeManager service: quiesce means no live processing job.
            if job_live {
                PipelineDecision::ObserveJob
            } else {
                PipelineDecision::EnterFinalApproval
            }
        }
        PipelineState::Awaiting3dApproval => {
            if !facts.final_approval_present {
                PipelineDecision::WaitForApproval { gate: "final" }
            } else {
                PipelineDecision::AdmitDeployment
            }
        }
        PipelineState::DeploymentStarting => {
            // Deployment can never happen before final approval, and never
            // without an explicitly configured engine project.
            if !facts.final_approval_present {
                return PipelineDecision::Block {
                    reason: "deployment requires final 3D approval — refusing to deploy"
                        .into(),
                };
            }
            if !facts.deployment_target_set {
                return PipelineDecision::Block {
                    reason: "no engine project target configured — refusing to invent one"
                        .into(),
                };
            }
            PipelineDecision::CreateDelivery
        }
        PipelineState::Deploying => PipelineDecision::ValidateDelivery,
        PipelineState::DeploymentValidating => PipelineDecision::ValidateDelivery,
        PipelineState::Completed
        | PipelineState::Failed
        | PipelineState::Blocked
        | PipelineState::Cancelled => PipelineDecision::Noop {
            reason: format!("pipeline is terminal in {}", record.state.as_str()),
        },
        PipelineState::Cancelling => PipelineDecision::Noop {
            reason: "cancellation in progress — executor drains owned work".into(),
        },
    }
}

/// Shared job-observation arm: lost link blocks (never fabricate), completed
/// advances to validation, failed/cancelled fails the stage.
fn observe_stage_job(
    facts: &StageFacts,
    stage: &str,
    on_completed: PipelineDecision,
) -> PipelineDecision {
    let Some(job) = facts.job.as_ref() else {
        return PipelineDecision::Block {
            reason: format!("{stage} job link lost — refusing to fabricate progress"),
        };
    };
    match job.status.as_str() {
        "queued" | "running" => PipelineDecision::ObserveJob,
        "completed" => on_completed,
        "failed" | "cancelled" => PipelineDecision::Fail {
            reason: format!("{stage} job {} ended with status {}", job.job_id, job.status),
        },
        other => PipelineDecision::Block {
            reason: format!("unknown {stage} job status: {other}"),
        },
    }
}

/// VRAM admission floor. Unknown VRAM blocks: starting a heavy provider
/// without a fresh reading is never allowed.
fn vram_floor(facts: &StageFacts) -> Result<(), PipelineError> {
    match facts.vram_free_mib {
        None => Err(PipelineError::Blocked(
            "free VRAM unknown — refusing provider admission".into(),
        )),
        Some(free) if free < PIPELINE_VRAM_FLOOR_MIB => Err(PipelineError::Blocked(format!(
            "only {free} MiB free VRAM, need at least {PIPELINE_VRAM_FLOOR_MIB} MiB"
        ))),
        Some(_) => Ok(()),
    }
}

/// Pre-admission check the executor runs before creating any provider job:
/// VRAM floor holds, no live pipeline job, and the named previous provider
/// is fully quiesced (port closed AND no live owned process).
pub fn admit_provider(
    facts: &StageFacts,
    previous: &EngineFacts,
    previous_name: &str,
) -> Result<(), PipelineError> {
    vram_floor(facts)?;
    if facts
        .job
        .as_ref()
        .is_some_and(|job| matches!(job.status.as_str(), "queued" | "running"))
    {
        return Err(PipelineError::Blocked(
            "a pipeline job is still live — refusing concurrent admission".into(),
        ));
    }
    if previous.port_open {
        return Err(PipelineError::Blocked(format!(
            "{previous_name} port still open — refusing to start the next provider"
        )));
    }
    if previous.pid_alive {
        return Err(PipelineError::Blocked(format!(
            "{previous_name} process still alive — refusing to start the next provider"
        )));
    }
    Ok(())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}

fn db_error(error: rusqlite::Error) -> PipelineError {
    PipelineError::Database(error.to_string())
}

fn parse_record(row: &rusqlite::Row) -> Result<PipelineRecord, rusqlite::Error> {
    let state_text: String = row.get("state")?;
    let spec_text: String = row.get("spec_json")?;
    Ok(PipelineRecord {
        pipeline_id: row.get("pipeline_id")?,
        state: PipelineState::parse(&state_text).unwrap_or(PipelineState::Blocked),
        spec: serde_json::from_str(&spec_text).unwrap_or_default(),
        image_job_id: row.get("image_job_id")?,
        image_asset_id: row.get("image_asset_id")?,
        image_checksum: row.get("image_checksum")?,
        image_approval_at_ms: row.get("image_approval_at_ms")?,
        hunyuan_job_id: row.get("hunyuan_job_id")?,
        model_asset_id: row.get("model_asset_id")?,
        model_checksum: row.get("model_checksum")?,
        processing_job_id: row.get("processing_job_id")?,
        processed_asset_id: row.get("processed_asset_id")?,
        processed_checksum: row.get("processed_checksum")?,
        final_approval_at_ms: row.get("final_approval_at_ms")?,
        delivery_id: row.get("delivery_id")?,
        delivery_engine: row.get("delivery_engine")?,
        unity_project_root: row.get("unity_project_root")?,
        failure_reason: row.get("failure_reason")?,
        created_at_ms: row.get("created_at_ms")?,
        updated_at_ms: row.get("updated_at_ms")?,
    })
}

const RECORD_COLUMNS: &str = "pipeline_id, project_id, state, spec_json, image_job_id, image_asset_id, image_checksum, image_approval_at_ms, hunyuan_job_id, model_asset_id, model_checksum, processing_job_id, processed_asset_id, processed_checksum, final_approval_at_ms, delivery_id, delivery_engine, unity_project_root, failure_reason, created_at_ms, updated_at_ms";

/// Start a new pipeline. Refuses when another pipeline is still active, so
/// duplicate runs can never launch duplicate providers.
pub fn start_pipeline(
    project: &ProjectState,
    spec: PipelineSpec,
) -> Result<PipelineRecord, PipelineError> {
    spec.validate()?;
    let db = project
        .db
        .lock()
        .map_err(|_| PipelineError::Database("lock".into()))?;
    let active: Option<(String, String)> = db
        .query_row(
            "SELECT pipeline_id, state FROM sequential_pipelines WHERE project_id=?1 AND state NOT IN ('completed','failed','blocked','cancelled') ORDER BY created_at_ms DESC LIMIT 1",
            rusqlite::params![project.manifest.project_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(db_error)?;
    if let Some((id, state)) = active {
        return Err(PipelineError::AlreadyActive(format!("{id} in {state}")));
    }
    let now = now_ms();
    let pipeline_id = Uuid::now_v7().to_string();
    let spec_json =
        serde_json::to_string(&spec).map_err(|e| PipelineError::InvalidSpec(e.to_string()))?;
    db.execute(
        "INSERT INTO sequential_pipelines (pipeline_id, project_id, state, spec_json, created_at_ms, updated_at_ms) VALUES (?1,?2,'idle',?3,?4,?4)",
        rusqlite::params![pipeline_id, project.manifest.project_id, spec_json, now],
    )
    .map_err(db_error)?;
    db.execute(
        "INSERT INTO sequential_pipeline_events (pipeline_id, from_state, to_state, detail, recorded_at_ms) VALUES (?1,'','idle','pipeline started',?2)",
        rusqlite::params![pipeline_id, now],
    )
    .map_err(db_error)?;
    drop(db);
    load_pipeline(project, &pipeline_id)
}

/// The newest non-terminal pipeline for this project, or [`PipelineError::NoActivePipeline`].
pub fn require_active_pipeline(
    project: &ProjectState,
) -> Result<PipelineRecord, PipelineError> {
    load_active_pipeline(project)?.ok_or(PipelineError::NoActivePipeline)
}

/// The newest non-terminal pipeline for this project, if any.
pub fn load_active_pipeline(
    project: &ProjectState,
) -> Result<Option<PipelineRecord>, PipelineError> {
    let db = project
        .db
        .lock()
        .map_err(|_| PipelineError::Database("lock".into()))?;
    let record = db
        .query_row(
            &format!(
                "SELECT {RECORD_COLUMNS} FROM sequential_pipelines WHERE project_id=?1 AND state NOT IN ('completed','failed','blocked','cancelled') ORDER BY created_at_ms DESC LIMIT 1"
            ),
            rusqlite::params![project.manifest.project_id],
            parse_record,
        )
        .optional()
        .map_err(db_error)?;
    Ok(record)
}

pub fn load_pipeline(
    project: &ProjectState,
    pipeline_id: &str,
) -> Result<PipelineRecord, PipelineError> {
    let db = project
        .db
        .lock()
        .map_err(|_| PipelineError::Database("lock".into()))?;
    let record = db
        .query_row(
            &format!("SELECT {RECORD_COLUMNS} FROM sequential_pipelines WHERE pipeline_id=?1"),
            rusqlite::params![pipeline_id],
            parse_record,
        )
        .optional()
        .map_err(db_error)?
        .ok_or_else(|| PipelineError::NotFound(pipeline_id.into()))?;
    Ok(record)
}

/// Compare-and-swap state transition with an audit event. The expected
/// previous state must match, so two executors can never advance the same
/// pipeline twice.
pub fn transition(
    project: &ProjectState,
    pipeline_id: &str,
    from: PipelineState,
    to: PipelineState,
    detail: &str,
) -> Result<PipelineRecord, PipelineError> {
    let db = project
        .db
        .lock()
        .map_err(|_| PipelineError::Database("lock".into()))?;
    let now = now_ms();
    let moved = db
        .execute(
            "UPDATE sequential_pipelines SET state=?1, updated_at_ms=?2 WHERE pipeline_id=?3 AND state=?4",
            rusqlite::params![to.as_str(), now, pipeline_id, from.as_str()],
        )
        .map_err(db_error)?;
    if moved != 1 {
        return Err(PipelineError::IllegalTransition(
            from.as_str().into(),
            to.as_str().into(),
            "state changed underfoot — refusing double advance".into(),
        ));
    }
    db.execute(
        "INSERT INTO sequential_pipeline_events (pipeline_id, from_state, to_state, detail, recorded_at_ms) VALUES (?1,?2,?3,?4,?5)",
        rusqlite::params![pipeline_id, from.as_str(), to.as_str(), detail, now],
    )
    .map_err(db_error)?;
    drop(db);
    load_pipeline(project, pipeline_id)
}

/// Park the run in its current state with a recorded reason instead of a
/// terminal transition. Re-checkable conditions (a VRAM dip, a draining
/// port, a missing engine target) must not kill the run: the next tick
/// re-observes and advances when the condition clears. Genuine failure still
/// transitions to Failed/Blocked explicitly by the caller.
pub fn park_with_reason(
    project: &ProjectState,
    pipeline_id: &str,
    reason: &str,
) -> Result<(), PipelineError> {
    record_failure(project, pipeline_id, reason)
}

/// Process-wide tick exclusivity. Tauri invokes commands concurrently, so two
/// overlapping `pipeline_tick` calls could both pass `decide` on the same
/// state and both execute arms — creating a second provider job while the
/// first is still live (its linkage row overwritten, the orphan untracked)
/// or delivering twice. The executor holds this guard for the whole tick;
/// a refused tick returns the current view without acting.
static TICK_IN_FLIGHT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub struct TickGuard {
    _private: (),
}

impl Drop for TickGuard {
    fn drop(&mut self) {
        TICK_IN_FLIGHT.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

pub fn try_begin_tick() -> Option<TickGuard> {
    TICK_IN_FLIGHT
        .compare_exchange(
            false,
            true,
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
        )
        .ok()
        .map(|_| TickGuard { _private: () })
}

/// Record a failure reason on the row (the caller transitions to Failed).
pub fn record_failure(
    project: &ProjectState,
    pipeline_id: &str,
    reason: &str,
) -> Result<(), PipelineError> {
    let db = project
        .db
        .lock()
        .map_err(|_| PipelineError::Database("lock".into()))?;
    db.execute(
        "UPDATE sequential_pipelines SET failure_reason=?1, updated_at_ms=?2 WHERE pipeline_id=?3",
        rusqlite::params![reason, now_ms(), pipeline_id],
    )
    .map_err(db_error)?;
    Ok(())
}

/// Store stage linkage (job id / asset id / checksum columns).
pub fn set_linkage(
    project: &ProjectState,
    pipeline_id: &str,
    column: &str,
    value: &str,
) -> Result<(), PipelineError> {
    const ALLOWED: &[&str] = &[
        "image_job_id",
        "image_asset_id",
        "image_checksum",
        "hunyuan_job_id",
        "model_asset_id",
        "model_checksum",
        "processing_job_id",
        "processed_asset_id",
        "processed_checksum",
        "delivery_id",
        "delivery_engine",
        "unity_project_root",
    ];
    if !ALLOWED.contains(&column) {
        return Err(PipelineError::InvalidSpec(format!(
            "bad linkage column {column}"
        )));
    }
    let db = project
        .db
        .lock()
        .map_err(|_| PipelineError::Database("lock".into()))?;
    let sql = format!(
        "UPDATE sequential_pipelines SET {column}=?1, updated_at_ms=?2 WHERE pipeline_id=?3"
    );
    db.execute(&sql, rusqlite::params![value, now_ms(), pipeline_id])
        .map_err(db_error)?;
    Ok(())
}

pub fn set_approval_time(
    project: &ProjectState,
    pipeline_id: &str,
    image: bool,
    at_ms: i64,
) -> Result<(), PipelineError> {
    let db = project
        .db
        .lock()
        .map_err(|_| PipelineError::Database("lock".into()))?;
    let sql = if image {
        "UPDATE sequential_pipelines SET image_approval_at_ms=?1, updated_at_ms=?2 WHERE pipeline_id=?3"
    } else {
        "UPDATE sequential_pipelines SET final_approval_at_ms=?1, updated_at_ms=?2 WHERE pipeline_id=?3"
    };
    db.execute(sql, rusqlite::params![at_ms, now_ms(), pipeline_id])
        .map_err(db_error)?;
    Ok(())
}

// ── Output verification ────────────────────────────────────────────────

/// Independently validate an image file: exists, nonzero, decodable, and
/// report its real dimensions and format. Never trusts the asset row alone.
pub fn verify_image_file(path: &std::path::Path) -> Result<(u32, u32, String), PipelineError> {
    let bytes = std::fs::read(path)
        .map_err(|e| PipelineError::Validation(format!("image file unreadable: {e}")))?;
    if bytes.is_empty() {
        return Err(PipelineError::Validation("image file is empty".into()));
    }
    let reader = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .map_err(|e| PipelineError::Validation(format!("image format unrecognized: {e}")))?;
    let format = match reader.format() {
        Some(image::ImageFormat::Png) => "PNG",
        Some(image::ImageFormat::Jpeg) => "JPEG",
        Some(other) => {
            return Err(PipelineError::Validation(format!(
                "unsupported image format: {other:?}"
            )));
        }
        None => return Err(PipelineError::Validation("unknown image format".into())),
    };
    let (width, height) = image::GenericImageView::dimensions(
        &reader
            .decode()
            .map_err(|e| PipelineError::Validation(format!("image undecodable: {e}")))?,
    );
    if width == 0 || height == 0 {
        return Err(PipelineError::Validation(
            "image has zero dimensions".into(),
        ));
    }
    Ok((width, height, format.to_string()))
}

/// Independently validate a GLB file through the canonical structural
/// validator (header, declared length, JSON chunk, glTF structure, buffer
/// references). Magic bytes alone are never sufficient. Uses the
/// long-standing `model3d_validation` module so the pipeline depends only
/// on committed code.
pub fn verify_glb_file(path: &std::path::Path) -> Result<(), PipelineError> {
    let bytes = std::fs::read(path)
        .map_err(|e| PipelineError::Validation(format!("model file unreadable: {e}")))?;
    crate::model3d_validation::validate(&bytes, crate::model3d_validation::ModelFormat::Glb)
        .map(|_| ())
        .map_err(|e| PipelineError::Validation(e.to_string()))
}

/// Recompute a file's SHA-256 and compare with the registered checksum.
pub fn verify_file_checksum(path: &std::path::Path, expected: &str) -> Result<(), PipelineError> {
    use sha2::{Digest, Sha256};
    let bytes =
        std::fs::read(path).map_err(|e| PipelineError::Validation(format!("file unreadable: {e}")))?;
    let actual = format!("{:x}", Sha256::digest(&bytes));
    if actual != expected.to_ascii_lowercase() {
        return Err(PipelineError::Validation(format!(
            "checksum mismatch: file hashes to {actual}, record says {expected}"
        )));
    }
    Ok(())
}

/// The approval gate the tick executor uses: a live `valid_asset_approvals`
/// row for the right stage AND the asset row checksum still matching the
/// checksum bound at pipeline time AND the file on disk still hashing to it.
/// A modified asset fails closed here — stale approvals cannot pass.
pub fn approval_satisfied(
    project: &ProjectState,
    asset_id: &str,
    stage: &str,
    bound_checksum: &str,
) -> Result<bool, PipelineError> {
    let db = project
        .db
        .lock()
        .map_err(|_| PipelineError::Database("lock".into()))?;
    let row: Option<(String, String)> = db
        .query_row(
            "SELECT a.checksum, a.managed_master_path FROM assets a WHERE a.asset_id=?1 AND a.project_id=?2 AND EXISTS (SELECT 1 FROM valid_asset_approvals v WHERE v.asset_id=a.asset_id AND v.approval_stage=?3)",
            rusqlite::params![asset_id, project.manifest.project_id, stage],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(db_error)?;
    let Some((registered, master)) = row else {
        return Ok(false);
    };
    if registered.to_ascii_lowercase() != bound_checksum.to_ascii_lowercase() {
        return Ok(false);
    }
    drop(db);
    let path = std::path::PathBuf::from(&master);
    let path = if path.is_absolute() {
        path
    } else {
        project.root.join(path)
    };
    Ok(verify_file_checksum(&path, bound_checksum).is_ok())
}

/// Grace for a freshly admitted stage: between admission and job submission
/// there is legitimately no job and no provider yet. Only after this window
/// does a jobless starting state mean the creator died.
pub const START_GRACE_MS: i64 = 600_000;

/// Crash/restart recovery: an in-flight state whose tracked job row is gone
/// (not merely finished — finished rows still decide) with no live owned
/// provider process must block with a reason — never resume, never
/// auto-start. Waiting states are preserved untouched, freshly admitted
/// starting states get their submission window, and any present job row is
/// left for `decide` (completed → validate, failed → fail). Returns the
/// recovery transition the executor should persist, if any.
pub fn recover(
    record: &PipelineRecord,
    facts: &StageFacts,
    now_ms: i64,
) -> Option<(PipelineState, String)> {
    if !record.state.is_inflight() {
        return None;
    }
    // A present job row always decides, whatever its status: completed rows
    // advance to validation, failed rows fail the stage. Recovery only fires
    // when the tracked job itself is gone.
    if facts.job.is_some() {
        return None;
    }
    let starting = matches!(
        record.state,
        PipelineState::Idle
            | PipelineState::HunyuanStarting
            | PipelineState::ImageStarting
            | PipelineState::BlenderStarting
            | PipelineState::DeploymentStarting
    );
    // Idle is not inflight, so this arm is Hunyuan/Image/Blender/Deployment
    // starting: the admission window between the admit tick and the submit
    // tick legitimately has no job and no provider.
    if starting && now_ms.saturating_sub(record.updated_at_ms) < START_GRACE_MS {
        return None;
    }
    // Blender is a short-lived child: its liveness is the processing job,
    // already covered by the job-row check above. Only long-running services
    // can strand a PID.
    let provider_live = facts.a1111.pid_alive || facts.hunyuan.pid_alive;
    if provider_live {
        return None;
    }
    Some((
        PipelineState::Blocked,
        format!(
            "restart during {} with no tracked job and no owned provider process — refusing to auto-resume",
            record.state.as_str()
        ),
    ))
}

/// Read one asset row back: (master path, file size, checksum).
pub fn read_asset_row(
    project: &ProjectState,
    asset_id: &str,
) -> Result<(String, i64, String), PipelineError> {
    let db = project
        .db
        .lock()
        .map_err(|_| PipelineError::Database("lock".into()))?;
    let row: Option<(String, i64, String)> = db
        .query_row(
            "SELECT managed_master_path, file_size, checksum FROM assets WHERE asset_id=?1 AND project_id=?2",
            rusqlite::params![asset_id, project.manifest.project_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(db_error)?;
    row.ok_or_else(|| PipelineError::NotFound(format!("asset {asset_id}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record_in(state: PipelineState) -> PipelineRecord {
        PipelineRecord {
            pipeline_id: "0192f1c9-0000-7000-8000-000000000001".into(),
            state,
            spec: PipelineSpec::default(),
            image_job_id: None,
            image_asset_id: None,
            image_checksum: None,
            image_approval_at_ms: None,
            hunyuan_job_id: None,
            model_asset_id: None,
            model_checksum: None,
            processing_job_id: None,
            processed_asset_id: None,
            processed_checksum: None,
            final_approval_at_ms: None,
            delivery_id: None,
            delivery_engine: None,
            unity_project_root: None,
            failure_reason: None,
            created_at_ms: 1,
            updated_at_ms: 1,
        }
    }

    fn facts_with_vram(free: Option<u64>) -> StageFacts {
        StageFacts {
            vram_free_mib: free,
            ..Default::default()
        }
    }

    fn running_job(id: &str) -> JobFacts {
        JobFacts {
            job_id: id.into(),
            status: "running".into(),
            progress: 10,
        }
    }

    fn live_a1111() -> EngineFacts {
        EngineFacts {
            port_open: true,
            pid: Some(1234),
            pid_alive: true,
            owned_by_nexora: true,
            status: "ready".into(),
        }
    }

    #[test]
    fn idle_admits_image_job_when_vram_floor_holds() {
        let record = record_in(PipelineState::Idle);
        let facts = facts_with_vram(Some(3900));
        assert_eq!(decide(&record, &facts), PipelineDecision::CreateImageJob);
    }

    #[test]
    fn vram_below_floor_blocks_startup() {
        let record = record_in(PipelineState::Idle);
        for free in [None, Some(0), Some(3499)] {
            let decision = decide(&record, &facts_with_vram(free));
            assert!(
                matches!(decision, PipelineDecision::Block { .. }),
                "free={free:?} must block, got {decision:?}"
            );
        }
    }

    #[test]
    fn hunyuan_stage_blocked_while_a1111_alive() {
        let record = record_in(PipelineState::HunyuanGenerating);
        let mut facts = facts_with_vram(Some(3900));
        facts.a1111 = live_a1111();
        facts.job = Some(running_job("j"));
        assert!(matches!(
            decide(&record, &facts),
            PipelineDecision::Block { .. }
        ));
    }

    #[test]
    fn hunyuan_stage_blocked_while_a1111_port_open_even_without_pid() {
        // Closed-port-but-live-PID and live-port-but-no-PID both fail closed:
        // quiesce needs both halves to agree.
        let record = record_in(PipelineState::HunyuanGenerating);
        let mut facts = facts_with_vram(Some(3900));
        facts.a1111.port_open = true;
        facts.job = Some(running_job("j"));
        assert!(matches!(
            decide(&record, &facts),
            PipelineDecision::Block { .. }
        ));
    }

    #[test]
    fn lost_job_link_blocks_instead_of_fabricating() {
        for state in [
            PipelineState::ImageGenerating,
            PipelineState::HunyuanGenerating,
            PipelineState::BlenderProcessing,
        ] {
            let record = record_in(state);
            let facts = facts_with_vram(Some(3900));
            assert!(
                matches!(decide(&record, &facts), PipelineDecision::Block { .. }),
                "{state:?} without a job must block"
            );
        }
    }

    #[test]
    fn completed_job_advances_to_validation() {
        let record = record_in(PipelineState::ImageGenerating);
        let mut facts = facts_with_vram(Some(3900));
        facts.job = Some(JobFacts {
            job_id: "j".into(),
            status: "completed".into(),
            progress: 100,
        });
        assert_eq!(
            decide(&record, &facts),
            PipelineDecision::ValidateImageOutput
        );
    }

    #[test]
    fn failed_job_is_terminal_failure_not_silent_skip() {
        let record = record_in(PipelineState::HunyuanGenerating);
        let mut facts = facts_with_vram(Some(3900));
        facts.job = Some(JobFacts {
            job_id: "j".into(),
            status: "failed".into(),
            progress: 40,
        });
        assert!(
            matches!(decide(&record, &facts), PipelineDecision::Fail { .. }),
            "a failed job must fail the stage"
        );
    }

    #[test]
    fn image_gate_waits_without_approval_and_admits_with_it() {
        let record = record_in(PipelineState::AwaitingImageApproval);
        let facts = facts_with_vram(Some(3900));
        assert_eq!(
            decide(&record, &facts),
            PipelineDecision::WaitForApproval { gate: "image" },
            "without approval the gate must wait, never admit"
        );
        let mut approved = facts_with_vram(Some(3900));
        approved.image_approval_present = true;
        assert_eq!(
            decide(&record, &approved),
            PipelineDecision::AdmitHunyuan
        );
    }

    #[test]
    fn awaiting_approval_never_admits_while_provider_live() {
        let record = record_in(PipelineState::AwaitingImageApproval);
        let mut facts = facts_with_vram(Some(3900));
        facts.a1111 = live_a1111();
        facts.image_approval_present = true;
        assert!(
            matches!(decide(&record, &facts), PipelineDecision::Block { .. }),
            "approval wait must not admit hunyuan while A1111 lives"
        );
    }

    #[test]
    fn blender_admitted_only_after_hunyuan_quiesced() {
        let record = record_in(PipelineState::HunyuanStopping);
        let mut facts = facts_with_vram(Some(3900));
        facts.hunyuan = live_a1111();
        assert_eq!(
            decide(&record, &facts),
            PipelineDecision::StopEngine { engine: "hunyuan3d" }
        );
        let quiet = facts_with_vram(Some(3900));
        assert_eq!(
            decide(&record, &quiet),
            PipelineDecision::AdmitBlender
        );
    }

    #[test]
    fn deployment_refused_before_final_approval() {
        let record = record_in(PipelineState::DeploymentStarting);
        let mut facts = facts_with_vram(Some(3900));
        facts.deployment_target_set = true;
        assert!(
            matches!(decide(&record, &facts), PipelineDecision::Block { .. }),
            "deployment without final approval must block"
        );
        facts.final_approval_present = true;
        facts.deployment_target_set = false;
        assert!(
            matches!(decide(&record, &facts), PipelineDecision::Block { .. }),
            "deployment without an explicit target must block"
        );
        facts.deployment_target_set = true;
        assert_eq!(decide(&record, &facts), PipelineDecision::CreateDelivery);
    }

    #[test]
    fn final_gate_waits_without_approval_and_admits_with_it() {
        let record = record_in(PipelineState::Awaiting3dApproval);
        let facts = facts_with_vram(Some(3900));
        assert_eq!(
            decide(&record, &facts),
            PipelineDecision::WaitForApproval { gate: "final" }
        );
        let mut approved = facts_with_vram(Some(3900));
        approved.final_approval_present = true;
        assert_eq!(
            decide(&record, &approved),
            PipelineDecision::AdmitDeployment
        );
    }

    #[test]
    fn restart_during_inflight_blocks_without_tracked_job() {
        for state in [
            PipelineState::ImageGenerating,
            PipelineState::HunyuanGenerating,
            PipelineState::BlenderProcessing,
            PipelineState::ImageStopping,
            PipelineState::Deploying,
        ] {
            let record = record_in(state);
            let facts = facts_with_vram(Some(3900));
            let recovery = recover(&record, &facts, 999_999_999);
            assert!(
                matches!(recovery, Some((PipelineState::Blocked, _))),
                "{state:?} restart with no job row must block"
            );
        }
    }

    #[test]
    fn present_job_row_defers_to_decide_even_when_finished() {
        // A completed row between ticks is validation work, not a crash: the
        // live run proved recovery must not steal it.
        for (state, status) in [
            (PipelineState::ImageGenerating, "completed"),
            (PipelineState::HunyuanGenerating, "completed"),
            (PipelineState::BlenderProcessing, "completed"),
            (PipelineState::BlenderStopping, "completed"),
            (PipelineState::ImageGenerating, "failed"),
        ] {
            let record = record_in(state);
            let mut facts = facts_with_vram(Some(3900));
            facts.job = Some(JobFacts {
                job_id: "j".into(),
                status: status.into(),
                progress: 100,
            });
            assert!(
                recover(&record, &facts, 999_999_999).is_none(),
                "{state:?} with a {status} row must defer to decide"
            );
        }
    }

    #[test]
    fn fresh_admission_keeps_submission_window_then_blocks() {
        let mut record = record_in(PipelineState::HunyuanStarting);
        let facts = facts_with_vram(Some(3900));
        // Just admitted: no job and no provider is legitimate.
        record.updated_at_ms = 1_000_000;
        assert!(recover(&record, &facts, 1_000_001).is_none());
        // Grace expired with still nothing submitted: the creator died.
        assert!(matches!(
            recover(&record, &facts, 1_000_000 + START_GRACE_MS + 1),
            Some((PipelineState::Blocked, _))
        ));
    }

    #[test]
    fn restart_preserves_approval_wait_without_launching() {
        for state in [
            PipelineState::AwaitingImageApproval,
            PipelineState::Awaiting3dApproval,
            PipelineState::Completed,
            PipelineState::Failed,
            PipelineState::Blocked,
        ] {
            let record = record_in(state);
            let facts = facts_with_vram(Some(3900));
            assert!(
                recover(&record, &facts, 999_999_999).is_none(),
                "{state:?} must survive restart untouched"
            );
        }
    }

    #[test]
    fn admit_provider_requires_quiesce_and_floor() {
        let facts = facts_with_vram(Some(3900));
        let quiet = EngineFacts::default();
        assert!(admit_provider(&facts, &quiet, "a1111").is_ok());
        assert!(admit_provider(&facts_with_vram(Some(100)), &quiet, "a1111").is_err());
        assert!(admit_provider(&facts_with_vram(None), &quiet, "a1111").is_err());
        let mut live = facts_with_vram(Some(3900));
        live.a1111 = live_a1111();
        // A live previous provider blocks even with VRAM to spare.
        assert!(admit_provider(&live, &live.a1111, "a1111").is_err());
    }

    #[test]
    fn terminal_states_are_noop() {
        for state in [
            PipelineState::Completed,
            PipelineState::Failed,
            PipelineState::Blocked,
            PipelineState::Cancelled,
        ] {
            let record = record_in(state);
            assert!(
                matches!(
                    decide(&record, &facts_with_vram(Some(3900))),
                    PipelineDecision::Noop { .. }
                ),
                "{state:?} must be a noop"
            );
            assert!(state.is_terminal());
        }
        assert!(!PipelineState::AwaitingImageApproval.is_terminal());
        assert!(PipelineState::AwaitingImageApproval.is_waiting());
        assert!(PipelineState::Awaiting3dApproval.is_waiting());
    }

    #[test]
    fn spec_validation_rejects_bad_params() {
        let mut spec = PipelineSpec::default();
        assert!(spec.validate().is_ok());
        spec.image_prompt = "   ".into();
        assert!(spec.validate().is_err());
        let mut spec = PipelineSpec::default();
        spec.hunyuan_quality = "ultra".into();
        assert!(spec.validate().is_err());
        let mut spec = PipelineSpec::default();
        spec.blender_profile = "sculpt".into();
        assert!(spec.validate().is_err());
    }

    #[test]
    fn glb_validator_rejects_garbage() {
        assert!(verify_glb_file(std::path::Path::new("/nonexistent/x.glb")).is_err());
        let dir = std::env::temp_dir();
        let bad = dir.join("nexora-pipeline-test-bad.glb");
        std::fs::write(&bad, b"not a glb at all").unwrap();
        assert!(verify_glb_file(&bad).is_err());
        let _ = std::fs::remove_file(&bad);
    }

    fn test_project() -> (tempfile::TempDir, crate::project::ProjectState) {
        let dir = tempfile::tempdir().unwrap();
        let state =
            crate::project::ProjectState::create(&dir.path().join("project"), "Pipeline").unwrap();
        (dir, state)
    }

    fn image_asset_with_file(project: &crate::project::ProjectState, bytes: &[u8]) -> (String, String) {
        use sha2::{Digest, Sha256};
        let id = uuid::Uuid::now_v7().to_string();
        let relative = format!("assets/masters/{id}.png");
        let path = project.root.join(&relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        let checksum = format!("{:x}", Sha256::digest(bytes));
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO assets (asset_id, project_id, original_filename, managed_master_path,
                            file_size, checksum, imported_at_ms, status, media_kind, source_type, processing_status)
                     VALUES (?1, ?2, 'concept.png', ?3, ?4, ?5, 1, 'ready', 'image', 'generated', 'needs_review')",
                    rusqlite::params![id, project.manifest.project_id, relative, bytes.len() as i64, checksum],
                )
                .map(|_| ())
            })
            .unwrap();
        (id, checksum)
    }

    #[test]
    fn duplicate_pipeline_start_is_refused() {
        let (_dir, project) = test_project();
        let first = start_pipeline(&project, PipelineSpec::default()).unwrap();
        assert_eq!(first.state, PipelineState::Idle);
        let second = start_pipeline(&project, PipelineSpec::default());
        assert!(
            matches!(second, Err(PipelineError::AlreadyActive(_))),
            "a second concurrent pipeline must be refused, got {second:?}"
        );
        // The active loader still finds the first run.
        let active = load_active_pipeline(&project).unwrap().unwrap();
        assert_eq!(active.pipeline_id, first.pipeline_id);
    }

    #[test]
    fn transition_is_compare_and_swap() {
        let (_dir, project) = test_project();
        let record = start_pipeline(&project, PipelineSpec::default()).unwrap();
        // Wrong expected state refuses: no double advance.
        let bad = transition(
            &project,
            &record.pipeline_id,
            PipelineState::ImageGenerating,
            PipelineState::ImageValidating,
            "sneaky",
        );
        assert!(matches!(bad, Err(PipelineError::IllegalTransition(_, _, _))));
        let advanced = transition(
            &project,
            &record.pipeline_id,
            PipelineState::Idle,
            PipelineState::ImageStarting,
            "admitted",
        )
        .unwrap();
        assert_eq!(advanced.state, PipelineState::ImageStarting);
    }

    #[test]
    fn approval_gate_requires_live_approval_and_matching_bytes() {
        let (_dir, project) = test_project();
        // Minimal valid PNG (1x1) so the file check passes; content is fixed.
        let bytes = vec![
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D,
            0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
            0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00,
            0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00,
            0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xFB, 0x54, 0xB0, 0x00, 0x00, 0x00,
            0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let (asset, checksum) = image_asset_with_file(&project, &bytes);
        // No approval yet: gate closed.
        assert!(!approval_satisfied(&project, &asset, "image_handoff", &checksum).unwrap());
        crate::jobs::approve_image_asset(&project, &asset, None).unwrap();
        // Live approval + matching bytes: gate open.
        assert!(approval_satisfied(&project, &asset, "image_handoff", &checksum).unwrap());
        // Tamper the file after approval: stale approval fails closed.
        let path = project.root.join(format!("assets/masters/{asset}.png"));
        std::fs::write(&path, b"tampered").unwrap();
        assert!(!approval_satisfied(&project, &asset, "image_handoff", &checksum).unwrap());
    }

    /// Live-evidence check, run only when pointed at real masters:
    /// `NEXORA_LIVE_GLB` names a GLB file that the committed validator must
    /// accept. Skipped everywhere else — it asserts no fixture, only that
    /// the gate the pipeline enforces agrees with real approved bytes.
// engine: free reason=validates a live master GLB when one is supplied conditional=NEXORA_LIVE_GLB
    #[test]
    fn committed_validator_accepts_real_master_bytes() {
        let Ok(path) = std::env::var("NEXORA_LIVE_GLB") else {
            return;
        };
        let bytes = std::fs::read(&path).unwrap();
        verify_glb_file(std::path::Path::new(&path))
            .expect("a real approved master must pass the committed validator");
        assert!(!bytes.is_empty());
    }

    #[test]
    fn checksum_verifier_catches_tampering() {
        use sha2::{Digest, Sha256};
        let dir = std::env::temp_dir();
        let file = dir.join("nexora-pipeline-test-check.png");
        std::fs::write(&file, b"original bytes").unwrap();
        let good = format!("{:x}", Sha256::digest(b"original bytes"));
        assert!(verify_file_checksum(&file, &good).is_ok());
        assert!(verify_file_checksum(&file, &good.to_uppercase()).is_ok());
        std::fs::write(&file, b"tampered bytes").unwrap();
        assert!(verify_file_checksum(&file, &good).is_err());
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn park_with_reason_keeps_state_and_records_why() {
        // A recoverable blockage must park in-state (the next tick
        // re-evaluates), never terminally transition: the run stays active
        // so a cleared condition can advance it.
        let (_dir, project) = test_project();
        let record = start_pipeline(&project, PipelineSpec::default()).unwrap();
        park_with_reason(&project, &record.pipeline_id, "vram dipped").unwrap();
        let parked = load_pipeline(&project, &record.pipeline_id).unwrap();
        assert_eq!(parked.state, PipelineState::Idle);
        assert_eq!(parked.failure_reason.as_deref(), Some("vram dipped"));
        // Still active: the run was not killed by the blockage.
        let active = load_active_pipeline(&project).unwrap().unwrap();
        assert_eq!(active.pipeline_id, record.pipeline_id);
    }

    #[test]
    fn concurrent_ticks_are_refused_while_one_is_in_flight() {
        let first = try_begin_tick();
        assert!(first.is_some(), "the first tick must acquire the guard");
        assert!(
            try_begin_tick().is_none(),
            "a second concurrent tick must be refused while one is in flight"
        );
        drop(first);
        assert!(
            try_begin_tick().is_some(),
            "the guard must release when the tick finishes"
        );
    }
}
