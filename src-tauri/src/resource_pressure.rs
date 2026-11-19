//! Phase 2A.11 — resource pressure & admission foundation.
//!
//! NEXORA already refuses to start an engine when Windows commit is exhausted
//! ([`crate::resource_guard`]). That gate is the safety boundary and this
//! module never changes, weakens or bypasses it. What was missing was the layer
//! *above* it: one measured picture of the machine, an honest estimate of what
//! a task would cost, and an explanation of why a job is safe, waiting or
//! blocked — before anything is started.
//!
//! Three rules shape every decision here:
//!
//! 1. **Unknown is never safe.** A missing commit counter, a missing GPU
//!    reading or a stale snapshot produces [`AdmissionState::Unknown`] for a
//!    task that needs that resource, never [`AdmissionState::Safe`].
//! 2. **The new layer is advisory and strictly more conservative.** It can
//!    reject something the gate would allow; it can never allow something the
//!    gate refuses. [`AdmissionRequest::existing_gate`] is checked before any
//!    optimistic conclusion.
//! 3. **Estimates are labelled.** Nothing here pretends an estimate is a
//!    measurement: every figure carries [`EstimateConfidence`] and a source.
//!
//! No function in this module starts a process, loads a model, runs inference
//! or advances a queue. The queue is a review list, not a scheduler.

use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::hardware::{Confidence as HardwareConfidence, GpuSnapshot, HardwareSnapshot};
use crate::resource_guard::{self, MIB, MemoryStatus};

pub const RESOURCE_PRESSURE_SCHEMA_VERSION: u32 = 1;
/// A collected snapshot is reused for this long. Collection is on demand only —
/// there is no polling loop anywhere in this phase.
pub const SNAPSHOT_REUSE_MS: u64 = 5_000;
/// Older than this, an admission decision refuses to trust the reading.
pub const SNAPSHOT_STALE_MS: u64 = 15_000;
/// Advisory headroom the recommendation keeps free. This is NOT an admission
/// gate and does not alter [`resource_guard`]'s thresholds.
pub const COMMIT_HEADROOM_FLOOR_MIB: u64 = 2 * 1024;
pub const RAM_HEADROOM_FLOOR_MIB: u64 = 512;
pub const VRAM_HEADROOM_FLOOR_MIB: u64 = 256;
/// A review queue is a list for a human, not a job store: keep it tiny.
pub const MAX_REVIEW_ENTRIES: usize = 16;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PressureLevel {
    Normal,
    Moderate,
    High,
    Critical,
    /// The metric could not be measured. Never treated as normal.
    #[default]
    Unknown,
}

impl PressureLevel {
    /// Band classification for a percentage. Bands are observability bands and
    /// deliberately independent of the execution gate's thresholds.
    pub fn from_percent(percent: Option<u32>, moderate: u32, high: u32, critical: u32) -> Self {
        match percent {
            None => PressureLevel::Unknown,
            Some(value) if value >= critical => PressureLevel::Critical,
            Some(value) if value >= high => PressureLevel::High,
            Some(value) if value >= moderate => PressureLevel::Moderate,
            Some(_) => PressureLevel::Normal,
        }
    }
}

/// Where a measurement came from, so the UI can say more than a number.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MeasurementSource {
    /// `GlobalMemoryStatusEx` (Windows commit + physical counters).
    GlobalMemoryStatus,
    /// `nvidia-smi` (per-adapter dedicated VRAM).
    NvidiaSmi,
    /// `Win32_VideoController` through the CIM probe.
    WindowsCim,
    /// `GetSystemTimes` deltas between two collections.
    SystemTimes,
    /// Rust standard library / process table.
    ProcessTable,
    /// Nothing measured it.
    #[default]
    None,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MeasurementConfidence {
    /// The provider/OS reported the value directly.
    Reported,
    /// Derived from two observations or from a documented rule.
    Estimated,
    #[default]
    Unknown,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryPressure {
    pub total_mib: Option<u64>,
    pub available_mib: Option<u64>,
    pub used_mib: Option<u64>,
    /// Used / total, rounded down. `None` when a value is missing.
    pub pressure_percent: Option<u32>,
    pub level: PressureLevel,
    pub source: MeasurementSource,
    pub confidence: MeasurementConfidence,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitPressure {
    pub used_mib: Option<u64>,
    pub limit_mib: Option<u64>,
    pub headroom_mib: Option<u64>,
    pub pressure_percent: Option<u32>,
    pub level: PressureLevel,
    pub source: MeasurementSource,
    pub confidence: MeasurementConfidence,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuPressure {
    pub name: String,
    pub vendor: String,
    pub dedicated_total_mib: Option<u64>,
    pub dedicated_used_mib: Option<u64>,
    pub dedicated_free_mib: Option<u64>,
    /// Windows shared GPU memory. Not measurable without a DXGI/D3DKMT
    /// initialization that this phase deliberately avoids, so it stays `None`
    /// and must never be presented as VRAM.
    pub shared_total_mib: Option<u64>,
    pub shared_used_mib: Option<u64>,
    pub utilization_percent: Option<u32>,
    pub level: PressureLevel,
    pub source: MeasurementSource,
    pub confidence: MeasurementConfidence,
    pub error: Option<String>,
}

impl GpuPressure {
    /// True only for an adapter with a real dedicated-VRAM reading. Integrated
    /// adapters and unknown readings are not AI memory.
    pub fn dedicated_measurable(&self) -> bool {
        self.dedicated_total_mib.is_some_and(|total| total > 0)
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CpuPressure {
    pub model: Option<String>,
    pub logical_count: Option<usize>,
    /// Utilization between two `GetSystemTimes` samples. Absent on the first
    /// collection (no previous sample) — unknown, not zero.
    pub utilization_percent: Option<u32>,
    pub level: PressureLevel,
    pub source: MeasurementSource,
    pub confidence: MeasurementConfidence,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineResourceView {
    pub runtime_id: String,
    pub display_name: String,
    /// Lifecycle state from [`crate::engine_state`] (`idle`, `ready`, …).
    pub state: String,
    pub process_id: Option<u32>,
    /// Working set of the engine process, when the OS let us read it.
    pub working_set_mib: Option<u64>,
    pub owned_by_nexora: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceSnapshot {
    pub schema_version: u32,
    pub captured_at_ms: u64,
    /// Filled when a snapshot is served: how old it already was.
    pub age_ms: u64,
    pub stale: bool,
    pub memory: MemoryPressure,
    pub commit: CommitPressure,
    pub gpus: Vec<GpuPressure>,
    pub cpu: CpuPressure,
    pub engines: Vec<EngineResourceView>,
    /// Engine ids with a live job lease right now.
    pub busy_engines: Vec<String>,
    pub active_jobs: usize,
    /// Any generation or job is in flight (`gpu_guard::work_active`).
    pub heavy_work_active: bool,
    pub confidence: MeasurementConfidence,
    pub errors: Vec<String>,
}

impl ResourceSnapshot {
    /// The adapter an AI task would use: the first measurable dedicated GPU.
    /// An integrated adapter or an unknown reading is never chosen silently.
    pub fn primary_gpu(&self) -> Option<&GpuPressure> {
        self.gpus.iter().find(|gpu| gpu.dedicated_measurable())
    }

    pub fn age_at(&self, now_ms: u64) -> u64 {
        now_ms.saturating_sub(self.captured_at_ms)
    }

    pub fn is_stale_at(&self, now_ms: u64) -> bool {
        self.age_at(now_ms) > SNAPSHOT_STALE_MS
    }
}

// ---------------------------------------------------------------------------
// Snapshot construction (pure over gathered facts)
// ---------------------------------------------------------------------------

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// Facts gathered by the command layer. Everything is optional so a failed
/// probe is representable instead of becoming a zero.
#[derive(Clone, Debug, Default)]
pub struct SnapshotFacts {
    pub captured_at_ms: u64,
    pub memory: Option<MemoryStatus>,
    pub hardware: Option<HardwareSnapshot>,
    pub gpus: Vec<GpuPressure>,
    pub cpu_model: Option<String>,
    pub cpu_logical_count: Option<usize>,
    pub cpu_utilization: Option<CpuUtilization>,
    pub engines: Vec<EngineResourceView>,
    pub busy_engines: Vec<String>,
    pub active_jobs: usize,
    pub heavy_work_active: bool,
    pub errors: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuUtilization {
    pub percent: u32,
    pub sampled_at_ms: u64,
}

pub fn percent(used: u64, total: u64) -> Option<u32> {
    if total == 0 {
        return None;
    }
    // u128 keeps a pathological total from overflowing the multiply.
    Some(((used as u128).saturating_mul(100) / total as u128).min(100) as u32)
}

fn memory_pressure(status: Option<MemoryStatus>) -> MemoryPressure {
    match status {
        Some(status) => {
            let total = status.physical_total_mib;
            let available = status.physical_available_mib;
            let used = total.saturating_sub(available);
            let pressure_percent = percent(used, total);
            MemoryPressure {
                total_mib: Some(total),
                available_mib: Some(available),
                used_mib: Some(used),
                pressure_percent,
                level: PressureLevel::from_percent(pressure_percent, 70, 85, 93),
                source: MeasurementSource::GlobalMemoryStatus,
                confidence: MeasurementConfidence::Reported,
                error: None,
            }
        }
        None => MemoryPressure {
            source: MeasurementSource::None,
            error: Some("physical memory could not be measured".to_string()),
            ..Default::default()
        },
    }
}

fn commit_pressure(status: Option<MemoryStatus>) -> CommitPressure {
    match status {
        Some(status) => {
            let used = status.commit_used_mib;
            let limit = status.commit_limit_mib;
            let headroom = status.available_commit_mib;
            let pressure_percent = percent(used, limit);
            CommitPressure {
                used_mib: Some(used),
                limit_mib: Some(limit),
                headroom_mib: Some(headroom),
                pressure_percent,
                level: PressureLevel::from_percent(pressure_percent, 70, 85, 93),
                source: MeasurementSource::GlobalMemoryStatus,
                confidence: MeasurementConfidence::Reported,
                error: None,
            }
        }
        None => CommitPressure {
            source: MeasurementSource::None,
            error: Some("Windows commit charge could not be measured".to_string()),
            ..Default::default()
        },
    }
}

/// Classify one adapter. Dedicated pressure uses used/total; unknown used
/// keeps the level Unknown rather than assuming an idle card.
pub fn gpu_pressure_from_snapshot(gpu: &GpuSnapshot) -> GpuPressure {
    let total = gpu.vram_total_mib.filter(|value| *value > 0);
    let used = gpu
        .vram_used_mib
        .or_else(|| match (total, gpu.vram_free_mib) {
            (Some(total), Some(free)) => Some(total.saturating_sub(free)),
            _ => None,
        });
    let free = gpu.vram_free_mib.or_else(|| match (total, used) {
        (Some(total), Some(used)) => Some(total.saturating_sub(used)),
        _ => None,
    });
    let usage = match (used, total) {
        (Some(used), Some(total)) => percent(used, total),
        _ => None,
    };
    GpuPressure {
        name: gpu.name.clone(),
        vendor: gpu.vendor.clone(),
        dedicated_total_mib: total,
        dedicated_used_mib: used,
        dedicated_free_mib: free,
        shared_total_mib: None,
        shared_used_mib: None,
        utilization_percent: None,
        level: PressureLevel::from_percent(usage, 75, 90, 97),
        source: if gpu.source == "nvidia_smi" {
            MeasurementSource::NvidiaSmi
        } else {
            MeasurementSource::WindowsCim
        },
        confidence: match gpu.confidence {
            HardwareConfidence::High => MeasurementConfidence::Reported,
            HardwareConfidence::Medium | HardwareConfidence::Low => {
                MeasurementConfidence::Estimated
            }
            HardwareConfidence::Unknown => MeasurementConfidence::Unknown,
        },
        error: if total.is_none() {
            Some("dedicated VRAM was not reported for this adapter".to_string())
        } else if used.is_none() {
            Some("VRAM usage was not reported for this adapter".to_string())
        } else {
            None
        },
    }
}

/// Fold gathered facts into the snapshot the Brain and UI read.
pub fn build(facts: SnapshotFacts) -> ResourceSnapshot {
    let memory = memory_pressure(facts.memory);
    let commit = commit_pressure(facts.memory);
    let mut errors = facts.errors.clone();
    let gpus: Vec<GpuPressure> = if facts.gpus.is_empty() {
        facts
            .hardware
            .as_ref()
            .map(|hardware| {
                hardware
                    .gpus
                    .iter()
                    .map(gpu_pressure_from_snapshot)
                    .collect()
            })
            .unwrap_or_default()
    } else {
        facts.gpus
    };
    if gpus.is_empty() {
        errors.push("no GPU memory reading is available".to_string());
    }
    let cpu = CpuPressure {
        model: facts
            .cpu_model
            .or_else(|| facts.hardware.as_ref().map(|h| h.cpu_model.clone()))
            .filter(|model| !model.trim().is_empty() && model != "unknown"),
        logical_count: facts.cpu_logical_count.or_else(|| {
            facts
                .hardware
                .as_ref()
                .map(|hardware| hardware.cpu_logical_count)
        }),
        utilization_percent: facts.cpu_utilization.map(|sample| sample.percent.min(100)),
        level: PressureLevel::from_percent(
            facts.cpu_utilization.map(|sample| sample.percent.min(100)),
            60,
            85,
            95,
        ),
        source: if facts.cpu_utilization.is_some() {
            MeasurementSource::SystemTimes
        } else {
            MeasurementSource::None
        },
        confidence: if facts.cpu_utilization.is_some() {
            MeasurementConfidence::Estimated
        } else {
            MeasurementConfidence::Unknown
        },
    };
    let confidence = if memory.total_mib.is_some() && commit.limit_mib.is_some() {
        MeasurementConfidence::Reported
    } else if memory.total_mib.is_some() || commit.limit_mib.is_some() {
        MeasurementConfidence::Estimated
    } else {
        MeasurementConfidence::Unknown
    };
    ResourceSnapshot {
        schema_version: RESOURCE_PRESSURE_SCHEMA_VERSION,
        captured_at_ms: facts.captured_at_ms,
        age_ms: 0,
        stale: false,
        memory,
        commit,
        gpus,
        cpu,
        engines: facts.engines,
        busy_engines: facts.busy_engines,
        active_jobs: facts.active_jobs,
        heavy_work_active: facts.heavy_work_active,
        confidence,
        errors,
    }
}

// ---------------------------------------------------------------------------
// Task estimate framework
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobTask {
    TextToImage,
    ImageToImage,
    TextToVideo,
    ImageToVideo,
    #[serde(rename = "text_to_3d")]
    TextTo3d,
    #[serde(rename = "image_to_3d")]
    ImageTo3d,
    TextureGeneration,
    MeshProcessing,
    BlenderCleanup,
    LodGeneration,
    PromptGeneration,
}

impl JobTask {
    /// Local engine that performs the task, when NEXORA has one.
    pub fn local_engine(self) -> Option<&'static str> {
        match self {
            JobTask::TextToImage | JobTask::ImageToImage => Some("automatic1111"),
            JobTask::TextToVideo | JobTask::ImageToVideo => Some("comfyui"),
            JobTask::MeshProcessing | JobTask::BlenderCleanup | JobTask::LodGeneration => {
                Some("blender")
            }
            JobTask::TextTo3d | JobTask::ImageTo3d | JobTask::TextureGeneration => {
                Some("hunyuan3d")
            }
            JobTask::PromptGeneration => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            JobTask::TextToImage => "text to image",
            JobTask::ImageToImage => "image to image",
            JobTask::TextToVideo => "text to video",
            JobTask::ImageToVideo => "image to video",
            JobTask::TextTo3d => "text to 3D",
            JobTask::ImageTo3d => "image to 3D",
            JobTask::TextureGeneration => "texture generation",
            JobTask::MeshProcessing => "mesh processing",
            JobTask::BlenderCleanup => "Blender cleanup",
            JobTask::LodGeneration => "LOD generation",
            JobTask::PromptGeneration => "prompt generation",
        }
    }

    pub fn needs_gpu(self) -> bool {
        !matches!(self, JobTask::PromptGeneration)
    }
}

/// Scale inputs. All are optional because a caller may not know them yet.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobScale {
    pub batch: Option<u32>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub frames: Option<u32>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EstimateConfidence {
    /// The model reported its own requirement.
    Reported,
    /// Derived from an observed engine footprint and the task's scale.
    Estimated,
    #[default]
    Unknown,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceEstimate {
    /// Physical RAM the task is expected to touch.
    pub ram_mib: Option<u64>,
    /// Private commit the task is expected to reserve (Windows).
    pub commit_mib: Option<u64>,
    /// Dedicated VRAM the task needs kept free.
    pub vram_mib: Option<u64>,
    pub confidence: EstimateConfidence,
    /// Human-readable provenance of the numbers above.
    pub sources: Vec<String>,
    /// Inputs that were missing, so the caller can explain an Unknown.
    pub missing_inputs: Vec<String>,
    pub explanation: String,
}

/// Observed per-engine dedicated-VRAM footprint on the reference 4 GB card.
/// These are *estimates* with a documented source, never measured per job.
fn observed_engine_vram_mib(engine: &str) -> Option<u64> {
    match engine {
        "automatic1111" => Some(3_800),
        "hunyuan3d" => Some(3_900),
        "comfyui" => Some(2_500),
        "blender" => Some(700),
        _ => None,
    }
}

fn scale_factor(scale: &JobScale, task: JobTask) -> (u64, Vec<String>) {
    let mut notes = Vec::new();
    let mut factor = 100u64;
    let batch = scale.batch.unwrap_or(1).clamp(1, 8);
    if batch > 1 {
        // Each extra image adds a diminishing share, capped at +50%.
        factor += (batch as u64 - 1) * 15;
        notes.push(format!("batch {batch}"));
    }
    if let (Some(width), Some(height)) = (scale.width, scale.height)
        && width > 0
        && height > 0
    {
        let pixels = u64::from(width).saturating_mul(u64::from(height));
        let reference = 1024u64 * 1024;
        if pixels > reference {
            factor = factor.saturating_add((pixels / reference - 1).min(100) * 20);
            notes.push(format!("{width}×{height}"));
        }
    }
    if matches!(task, JobTask::TextToVideo | JobTask::ImageToVideo)
        && let Some(frames) = scale.frames
        && frames > 49
    {
        factor = factor.saturating_add(u64::from(frames - 49).min(200));
        notes.push(format!("{frames} frames"));
    }
    (factor.min(250), notes)
}

/// Estimate a task's footprint. The engine's observed demand is the floor; the
/// task's scale adjusts it; an explicit model requirement always wins over the
/// engine estimate and is labelled Reported.
pub fn estimate(
    task: JobTask,
    scale: &JobScale,
    engine: Option<&str>,
    model_ram_mib: Option<u64>,
    model_vram_mib: Option<u64>,
) -> ResourceEstimate {
    if task == JobTask::PromptGeneration {
        return ResourceEstimate {
            confidence: EstimateConfidence::Estimated,
            sources: vec!["cloud or local chat provider handles the request".to_string()],
            explanation:
                "Prompt generation runs on a chat provider; no heavy local engine is involved."
                    .to_string(),
            ..Default::default()
        };
    }
    let (factor, scale_notes) = scale_factor(scale, task);
    let demand = engine.and_then(resource_guard::demand_for);
    let engine_vram = engine.and_then(observed_engine_vram_mib);
    let mut missing = Vec::new();

    let (ram_mib, commit_mib) = match demand {
        Some(demand) => (
            Some(demand.physical_mib.saturating_mul(factor) / 100),
            Some(demand.commit_mib.saturating_mul(factor) / 100),
        ),
        None => {
            missing.push("engine footprint".to_string());
            (None, None)
        }
    };
    let vram_mib = match (model_vram_mib, engine_vram) {
        (Some(reported), _) => Some(reported),
        (None, Some(observed)) => Some(observed.saturating_mul(factor) / 100),
        (None, None) => {
            if task.needs_gpu() {
                missing.push("GPU footprint".to_string());
            }
            None
        }
    };
    let ram_mib = model_ram_mib.or(ram_mib);
    let confidence = if model_vram_mib.is_some() || model_ram_mib.is_some() {
        EstimateConfidence::Reported
    } else if ram_mib.is_some() || vram_mib.is_some() {
        EstimateConfidence::Estimated
    } else {
        EstimateConfidence::Unknown
    };
    let mut sources = Vec::new();
    if demand.is_some() {
        sources.push("observed engine demand (resource_guard)".to_string());
    }
    if model_vram_mib.is_some() || model_ram_mib.is_some() {
        sources.push("model resource profile".to_string());
    }
    if engine_vram.is_some() && model_vram_mib.is_none() {
        sources.push("observed engine VRAM footprint".to_string());
    }
    let scale_text = if scale_notes.is_empty() {
        "default scale".to_string()
    } else {
        scale_notes.join(", ")
    };
    let explanation = match confidence {
        EstimateConfidence::Unknown => format!(
            "No footprint is known for {} — {}.",
            task.label(),
            if missing.is_empty() {
                "the provider reports nothing".to_string()
            } else {
                format!("missing {}", missing.join(", "))
            }
        ),
        _ => format!(
            "{} estimate for {} at {} using {}.",
            if confidence == EstimateConfidence::Reported {
                "Reported"
            } else {
                "Derived"
            },
            task.label(),
            scale_text,
            if sources.is_empty() {
                "no source".to_string()
            } else {
                sources.join(" + ")
            }
        ),
    };
    ResourceEstimate {
        ram_mib,
        commit_mib,
        vram_mib,
        confidence,
        sources,
        missing_inputs: missing,
        explanation,
    }
}

// ---------------------------------------------------------------------------
// Advisory admission
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AdmissionState {
    Safe,
    SafeWithWarning,
    WaitForResources,
    Blocked,
    Unknown,
    AlreadyRunning,
    Unsupported,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockerKind {
    TaskUnsupported,
    ExistingGateRejected,
    ProviderNotConfigured,
    ProviderOffline,
    ProviderBusy,
    HeavyWorkloadActive,
    SnapshotStale,
    MeasurementUnavailable,
    InsufficientPhysicalRam,
    InsufficientCommit,
    InsufficientVram,
    ModelRequirementsUnknown,
    PressureHigh,
    PressureCritical,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdmissionBlocker {
    pub kind: BlockerKind,
    pub detail: String,
    /// Measured/estimated numbers behind the blocker, when there are any.
    pub required_mib: Option<u64>,
    pub available_mib: Option<u64>,
}

/// What the existing safety gate said. The advisory layer cannot overrule a
/// refusal, and the caller must pass the real gate result (never an assumed
/// "allowed").
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "state", content = "detail")]
pub enum ExistingGate {
    Allowed,
    Refused(String),
    NotApplicable,
}

#[derive(Clone, Debug)]
pub struct AdmissionRequest {
    pub task: JobTask,
    pub provider_id: String,
    pub provider_label: String,
    pub enabled: bool,
    pub ready: bool,
    pub startable: bool,
    pub busy: bool,
    /// A cloud provider: the task needs no local RAM or VRAM headroom.
    pub remote: bool,
    pub task_supported: bool,
    pub already_running: bool,
    pub existing_gate: ExistingGate,
    pub estimate: ResourceEstimate,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Admission {
    pub state: AdmissionState,
    pub task: JobTask,
    pub provider_id: String,
    pub provider_label: String,
    pub estimate: ResourceEstimate,
    pub blockers: Vec<AdmissionBlocker>,
    /// Plain-language answer to "why is this allowed, waiting or blocked?".
    pub explanation: String,
    pub snapshot_age_ms: u64,
    pub snapshot_stale: bool,
    pub decided_at_ms: u64,
}

fn blocker(
    kind: BlockerKind,
    detail: impl Into<String>,
    required: Option<u64>,
    available: Option<u64>,
) -> AdmissionBlocker {
    AdmissionBlocker {
        kind,
        detail: detail.into(),
        required_mib: required,
        available_mib: available,
    }
}

fn decide(
    state: AdmissionState,
    request: &AdmissionRequest,
    blockers: Vec<AdmissionBlocker>,
    snapshot: &ResourceSnapshot,
    now_ms: u64,
) -> Admission {
    let explanation = if blockers.is_empty() {
        match state {
            AdmissionState::Safe => format!(
                "{} can run {} now: memory, commit and GPU headroom all cover the estimate.",
                request.provider_label,
                request.task.label()
            ),
            AdmissionState::SafeWithWarning => format!(
                "{} can run {} with a caveat; see the notes.",
                request.provider_label,
                request.task.label()
            ),
            AdmissionState::AlreadyRunning => format!(
                "{} already has a job for {} in flight.",
                request.provider_label,
                request.task.label()
            ),
            _ => format!("No decision was reached for {}.", request.task.label()),
        }
    } else {
        format!(
            "{}: {}",
            request.task.label(),
            blockers
                .iter()
                .map(|blocker| blocker.detail.clone())
                .collect::<Vec<_>>()
                .join(" · ")
        )
    };
    Admission {
        state,
        task: request.task,
        provider_id: request.provider_id.clone(),
        provider_label: request.provider_label.clone(),
        estimate: request.estimate.clone(),
        blockers,
        explanation,
        snapshot_age_ms: snapshot.age_at(now_ms),
        snapshot_stale: snapshot.is_stale_at(now_ms),
        decided_at_ms: now_ms,
    }
}

/// The advisory decision. Order matters: safety refusals and unknowns are
/// resolved before any optimistic resource conclusion.
pub fn admit(snapshot: &ResourceSnapshot, request: &AdmissionRequest, now_ms: u64) -> Admission {
    // 1. The task itself must be implemented by NEXORA at all.
    if !request.task_supported {
        return decide(
            AdmissionState::Unsupported,
            request,
            vec![blocker(
                BlockerKind::TaskUnsupported,
                format!(
                    "NEXORA has no implementation for {} on {}",
                    request.task.label(),
                    request.provider_label
                ),
                None,
                None,
            )],
            snapshot,
            now_ms,
        );
    }
    // 2. A refusal from the existing gate is final: the advisory layer may be
    //    stricter, never more permissive.
    if let ExistingGate::Refused(detail) = &request.existing_gate {
        return decide(
            AdmissionState::Blocked,
            request,
            vec![blocker(
                BlockerKind::ExistingGateRejected,
                format!("the existing resource gate refused this start: {detail}"),
                None,
                None,
            )],
            snapshot,
            now_ms,
        );
    }
    // 3. A task already in flight is neither safe to duplicate nor a failure.
    if request.already_running {
        return decide(
            AdmissionState::AlreadyRunning,
            request,
            Vec::new(),
            snapshot,
            now_ms,
        );
    }
    if !request.enabled {
        return decide(
            AdmissionState::Blocked,
            request,
            vec![blocker(
                BlockerKind::ProviderNotConfigured,
                format!(
                    "{} is switched off in its configuration",
                    request.provider_label
                ),
                None,
                None,
            )],
            snapshot,
            now_ms,
        );
    }
    // 4. Staleness makes a resource claim untrustworthy. A prompt-generation
    //    task or a cloud provider needs no local headroom, so it may proceed.
    let stale = snapshot.is_stale_at(now_ms);
    let needs_local_resources = request.task.needs_gpu()
        || request.estimate.commit_mib.is_some()
        || request.estimate.vram_mib.is_some()
        || request.estimate.ram_mib.is_some();
    if stale && needs_local_resources {
        return decide(
            AdmissionState::Unknown,
            request,
            vec![blocker(
                BlockerKind::SnapshotStale,
                format!(
                    "the last resource reading is {} s old, so it cannot justify a safe decision",
                    snapshot.age_at(now_ms) / 1000
                ),
                None,
                None,
            )],
            snapshot,
            now_ms,
        );
    }
    // A remote provider runs elsewhere: local headroom is irrelevant, but the
    // provider must actually be configured and answering.
    if request.remote {
        if !request.ready {
            return decide(
                AdmissionState::Blocked,
                request,
                vec![blocker(
                    BlockerKind::ProviderOffline,
                    format!(
                        "{} is not configured or not answering",
                        request.provider_label
                    ),
                    None,
                    None,
                )],
                snapshot,
                now_ms,
            );
        }
        return decide(AdmissionState::Safe, request, Vec::new(), snapshot, now_ms);
    }
    if request.busy {
        return decide(
            AdmissionState::WaitForResources,
            request,
            vec![blocker(
                BlockerKind::ProviderBusy,
                format!("{} is already serving a job", request.provider_label),
                None,
                None,
            )],
            snapshot,
            now_ms,
        );
    }
    if !request.ready && !request.startable {
        return decide(
            AdmissionState::Blocked,
            request,
            vec![blocker(
                BlockerKind::ProviderOffline,
                format!(
                    "{} is not running and is not installed as a demand-start engine",
                    request.provider_label
                ),
                None,
                None,
            )],
            snapshot,
            now_ms,
        );
    }
    if snapshot.heavy_work_active || snapshot.active_jobs > 0 {
        return decide(
            AdmissionState::WaitForResources,
            request,
            vec![blocker(
                BlockerKind::HeavyWorkloadActive,
                "another AI workload is already running; this machine admits one at a time"
                    .to_string(),
                None,
                None,
            )],
            snapshot,
            now_ms,
        );
    }
    if request.estimate.confidence == EstimateConfidence::Unknown && needs_local_resources {
        return decide(
            AdmissionState::Unknown,
            request,
            vec![blocker(
                BlockerKind::ModelRequirementsUnknown,
                format!(
                    "no footprint is known for {} — {}",
                    request.task.label(),
                    request.estimate.explanation
                ),
                None,
                None,
            )],
            snapshot,
            now_ms,
        );
    }
    // A local GPU task whose RAM or commit cost is unknown cannot be called
    // safe: we would be promising headroom we cannot size. VRAM alone is not
    // enough evidence (a Blender mesh task has no measured RAM profile).
    if request.task.needs_gpu()
        && (request.estimate.commit_mib.is_none() || request.estimate.ram_mib.is_none())
    {
        return decide(
            AdmissionState::Unknown,
            request,
            vec![blocker(
                BlockerKind::ModelRequirementsUnknown,
                format!(
                    "{} has no measured RAM/commit profile, so headroom cannot be verified",
                    request.estimate.explanation
                ),
                None,
                None,
            )],
            snapshot,
            now_ms,
        );
    }
    let mut warnings: Vec<AdmissionBlocker> = Vec::new();

    // 5. Commit headroom, then physical RAM. Both keep an advisory floor free;
    //    the actual gate remains authoritative.
    if let Some(required) = request.estimate.commit_mib {
        match snapshot.commit.headroom_mib {
            Some(available) => {
                let usable = available.saturating_sub(COMMIT_HEADROOM_FLOOR_MIB);
                if usable < required {
                    return decide(
                        AdmissionState::WaitForResources,
                        request,
                        vec![blocker(
                            BlockerKind::InsufficientCommit,
                            format!(
                                "needs {required} MiB commit plus {COMMIT_HEADROOM_FLOOR_MIB} MiB kept free, but only {available} MiB headroom is left"
                            ),
                            Some(required + COMMIT_HEADROOM_FLOOR_MIB),
                            Some(available),
                        )],
                        snapshot,
                        now_ms,
                    );
                }
            }
            None => {
                return decide(
                    AdmissionState::Unknown,
                    request,
                    vec![blocker(
                        BlockerKind::MeasurementUnavailable,
                        "Windows commit headroom could not be measured".to_string(),
                        None,
                        None,
                    )],
                    snapshot,
                    now_ms,
                );
            }
        }
    }
    if let Some(required) = request.estimate.ram_mib {
        match snapshot.memory.available_mib {
            Some(available) => {
                let usable = available.saturating_sub(RAM_HEADROOM_FLOOR_MIB);
                if usable < required {
                    return decide(
                        AdmissionState::WaitForResources,
                        request,
                        vec![blocker(
                            BlockerKind::InsufficientPhysicalRam,
                            format!(
                                "needs {required} MiB RAM plus {RAM_HEADROOM_FLOOR_MIB} MiB kept free, but only {available} MiB is available"
                            ),
                            Some(required + RAM_HEADROOM_FLOOR_MIB),
                            Some(available),
                        )],
                        snapshot,
                        now_ms,
                    );
                }
            }
            None => {
                return decide(
                    AdmissionState::Unknown,
                    request,
                    vec![blocker(
                        BlockerKind::MeasurementUnavailable,
                        "available physical memory could not be measured".to_string(),
                        None,
                        None,
                    )],
                    snapshot,
                    now_ms,
                );
            }
        }
    }
    if let Some(required) = request.estimate.vram_mib {
        if !request.task.needs_gpu() {
            // Nothing to check for a text-only task.
        } else if let Some(gpu) = snapshot.primary_gpu() {
            match gpu.dedicated_free_mib {
                Some(free) => {
                    let usable = free.saturating_sub(VRAM_HEADROOM_FLOOR_MIB);
                    if usable < required {
                        return decide(
                            AdmissionState::WaitForResources,
                            request,
                            vec![blocker(
                                BlockerKind::InsufficientVram,
                                format!(
                                    "needs {required} MiB VRAM plus {VRAM_HEADROOM_FLOOR_MIB} MiB kept free on {}, but only {free} MiB is free",
                                    gpu.name
                                ),
                                Some(required + VRAM_HEADROOM_FLOOR_MIB),
                                Some(free),
                            )],
                            snapshot,
                            now_ms,
                        );
                    }
                }
                None => {
                    return decide(
                        AdmissionState::Unknown,
                        request,
                        vec![blocker(
                            BlockerKind::MeasurementUnavailable,
                            format!("free VRAM on {} could not be measured", gpu.name),
                            None,
                            None,
                        )],
                        snapshot,
                        now_ms,
                    );
                }
            }
        } else {
            return decide(
                AdmissionState::Unknown,
                request,
                vec![blocker(
                    BlockerKind::MeasurementUnavailable,
                    "no dedicated GPU memory reading is available for a GPU task".to_string(),
                    None,
                    None,
                )],
                snapshot,
                now_ms,
            );
        }
    }

    // 6. Pressure bands are advisory: critical implies waiting, high is a
    //    warning, moderate/normal are informational.
    if snapshot.commit.level == PressureLevel::Critical
        || snapshot.memory.level == PressureLevel::Critical
    {
        return decide(
            AdmissionState::WaitForResources,
            request,
            vec![blocker(
                BlockerKind::PressureCritical,
                "the machine is under critical memory or commit pressure".to_string(),
                None,
                None,
            )],
            snapshot,
            now_ms,
        );
    }
    if snapshot.memory.level == PressureLevel::High
        || snapshot.commit.level == PressureLevel::High
        || snapshot
            .primary_gpu()
            .is_some_and(|gpu| gpu.level == PressureLevel::High)
    {
        warnings.push(blocker(
            BlockerKind::PressureHigh,
            "the machine is under high pressure; the job may run slowly".to_string(),
            None,
            None,
        ));
    }
    if !request.ready && request.startable {
        warnings.push(blocker(
            BlockerKind::ProviderOffline,
            format!(
                "{} is idle; the existing preflight must accept the start",
                request.provider_label
            ),
            None,
            None,
        ));
    }
    decide(
        if warnings.is_empty() {
            AdmissionState::Safe
        } else {
            AdmissionState::SafeWithWarning
        },
        request,
        warnings,
        snapshot,
        now_ms,
    )
}

// ---------------------------------------------------------------------------
// Advisory single-slot review queue
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueState {
    Pending,
    WaitingForResources,
    WaitingForProvider,
    ReadyForReview,
    Blocked,
    Cancelled,
}

#[derive(Clone, Debug)]
pub struct QueueEntry {
    pub id: String,
    pub request: AdmissionRequest,
    pub created_at_ms: u64,
    pub cancelled_at_ms: Option<u64>,
    pub admission: Admission,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueEntryView {
    pub id: String,
    pub task: JobTask,
    pub provider_id: String,
    pub provider_label: String,
    pub state: QueueState,
    pub admission_state: AdmissionState,
    pub estimate: ResourceEstimate,
    pub blockers: Vec<AdmissionBlocker>,
    pub explanation: String,
    pub created_at_ms: u64,
}

#[derive(Debug, Default)]
pub struct ReviewQueue {
    entries: Vec<QueueEntry>,
    next_id: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum QueueError {
    Full,
}

impl ReviewQueue {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a request for human review. It is evaluated immediately, but nothing
    /// is started and no resource is reserved.
    pub fn enqueue(
        &mut self,
        request: AdmissionRequest,
        snapshot: &ResourceSnapshot,
        now_ms: u64,
    ) -> Result<QueueEntryView, QueueError> {
        if self
            .entries
            .iter()
            .filter(|entry| entry.cancelled_at_ms.is_none())
            .count()
            >= MAX_REVIEW_ENTRIES
        {
            return Err(QueueError::Full);
        }
        let admission = admit(snapshot, &request, now_ms);
        self.next_id += 1;
        let entry = QueueEntry {
            id: format!("review-{}", self.next_id),
            request,
            created_at_ms: now_ms,
            cancelled_at_ms: None,
            admission,
        };
        let view = queue_view(&entry, QueueState::Pending);
        self.entries.push(entry);
        self.refresh(snapshot, now_ms);
        Ok(self
            .entries
            .iter()
            .find(|candidate| candidate.id == view.id)
            .map(candidate_view)
            .unwrap_or(view))
    }

    pub fn cancel(&mut self, id: &str, now_ms: u64) -> bool {
        match self.entries.iter_mut().find(|entry| entry.id == id) {
            Some(entry) if entry.cancelled_at_ms.is_none() => {
                entry.cancelled_at_ms = Some(now_ms);
                true
            }
            _ => false,
        }
    }

    #[cfg(test)]
    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|entry| entry.id != id);
        before != self.entries.len()
    }

    /// Re-evaluate every live entry against one snapshot. Only the first
    /// admissible entry becomes `ReadyForReview`; the rest wait, because this
    /// machine admits a single heavy workload at a time.
    pub fn refresh(&mut self, snapshot: &ResourceSnapshot, now_ms: u64) {
        let mut slot_taken = false;
        for entry in &mut self.entries {
            if entry.cancelled_at_ms.is_some() {
                entry.admission = decide_cancelled(&entry.request, snapshot, now_ms);
                continue;
            }
            let mut admission = admit(snapshot, &entry.request, now_ms);
            if slot_taken
                && matches!(
                    admission.state,
                    AdmissionState::Safe | AdmissionState::SafeWithWarning
                )
            {
                admission = decide(
                    AdmissionState::WaitForResources,
                    &entry.request,
                    vec![blocker(
                        BlockerKind::HeavyWorkloadActive,
                        "another reviewed job holds the single slot".to_string(),
                        None,
                        None,
                    )],
                    snapshot,
                    now_ms,
                );
            }
            if matches!(
                admission.state,
                AdmissionState::Safe | AdmissionState::SafeWithWarning
            ) {
                slot_taken = true;
            }
            entry.admission = admission;
        }
    }

    pub fn views(&self) -> Vec<QueueEntryView> {
        self.entries.iter().map(candidate_view).collect()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn decide_cancelled(
    request: &AdmissionRequest,
    snapshot: &ResourceSnapshot,
    now_ms: u64,
) -> Admission {
    Admission {
        state: AdmissionState::Blocked,
        task: request.task,
        provider_id: request.provider_id.clone(),
        provider_label: request.provider_label.clone(),
        estimate: request.estimate.clone(),
        blockers: Vec::new(),
        explanation: "cancelled by the user".to_string(),
        snapshot_age_ms: snapshot.age_at(now_ms),
        snapshot_stale: snapshot.is_stale_at(now_ms),
        decided_at_ms: now_ms,
    }
}

/// Map an admission to the queue state a human sees. Nothing here triggers
/// execution: `ReadyForReview` means "a person may authorize this".
pub fn queue_state(admission: &Admission) -> QueueState {
    match admission.state {
        AdmissionState::Safe | AdmissionState::SafeWithWarning => QueueState::ReadyForReview,
        AdmissionState::AlreadyRunning => QueueState::WaitingForProvider,
        AdmissionState::WaitForResources => {
            if admission
                .blockers
                .iter()
                .any(|blocker| blocker.kind == BlockerKind::ProviderBusy)
            {
                QueueState::WaitingForProvider
            } else {
                QueueState::WaitingForResources
            }
        }
        AdmissionState::Unknown => QueueState::WaitingForResources,
        AdmissionState::Blocked | AdmissionState::Unsupported => QueueState::Blocked,
    }
}

fn queue_view(entry: &QueueEntry, state: QueueState) -> QueueEntryView {
    QueueEntryView {
        id: entry.id.clone(),
        task: entry.request.task,
        provider_id: entry.request.provider_id.clone(),
        provider_label: entry.request.provider_label.clone(),
        state,
        admission_state: entry.admission.state,
        estimate: entry.request.estimate.clone(),
        blockers: entry.admission.blockers.clone(),
        explanation: entry.admission.explanation.clone(),
        created_at_ms: entry.created_at_ms,
    }
}

fn candidate_view(entry: &QueueEntry) -> QueueEntryView {
    let state = if entry.cancelled_at_ms.is_some() {
        QueueState::Cancelled
    } else {
        queue_state(&entry.admission)
    };
    queue_view(entry, state)
}

// ---------------------------------------------------------------------------
// Snapshot cache (on-demand collection only)
// ---------------------------------------------------------------------------

/// Last snapshot + last CPU sample. The cache never starts a timer: collection
/// happens when a caller asks, and repeat reads inside [`SNAPSHOT_REUSE_MS`]
/// are served the same reading.
#[derive(Default)]
pub struct PressureCache {
    last: Option<(u64, ResourceSnapshot)>,
    cpu_sample: Option<(u64, u64, u64, u64)>,
}

impl PressureCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cached(&self, now_ms: u64, reuse_ms: u64) -> Option<ResourceSnapshot> {
        self.last.as_ref().and_then(|(collected_at, snapshot)| {
            if now_ms.saturating_sub(*collected_at) <= reuse_ms {
                let mut snapshot = snapshot.clone();
                snapshot.age_ms = now_ms.saturating_sub(snapshot.captured_at_ms);
                snapshot.stale = snapshot.age_ms > SNAPSHOT_STALE_MS;
                Some(snapshot)
            } else {
                None
            }
        })
    }

    pub fn store(&mut self, snapshot: &ResourceSnapshot) {
        self.last = Some((snapshot.captured_at_ms, snapshot.clone()));
    }

    /// Record a CPU time sample and return utilization against the previous
    /// one. `None` until there are two samples far enough apart.
    pub fn sample_cpu(&mut self, now_ms: u64, times: SystemTimes) -> Option<CpuUtilization> {
        let previous = self.cpu_sample;
        self.cpu_sample = Some((now_ms, times.idle, times.kernel, times.user));
        let (previous_at, idle, kernel, user) = previous?;
        if now_ms.saturating_sub(previous_at) < 120 {
            return None;
        }
        utilization_between(
            (idle, kernel, user),
            (times.idle, times.kernel, times.user),
            now_ms,
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SystemTimes {
    pub idle: u64,
    pub kernel: u64,
    pub user: u64,
}

/// CPU utilization from two cumulative `GetSystemTimes` samples. `kernel`
/// already includes idle time, so total = kernel + user.
pub fn utilization_between(
    previous: (u64, u64, u64),
    current: (u64, u64, u64),
    sampled_at_ms: u64,
) -> Option<CpuUtilization> {
    let (prev_idle, prev_kernel, prev_user) = previous;
    let (idle, kernel, user) = current;
    let idle_delta = idle.checked_sub(prev_idle)?;
    let kernel_delta = kernel.checked_sub(prev_kernel)?;
    let user_delta = user.checked_sub(prev_user)?;
    let total = kernel_delta.checked_add(user_delta)?;
    if total == 0 || idle_delta > total {
        return None;
    }
    let busy = total.saturating_sub(idle_delta);
    Some(CpuUtilization {
        percent: ((busy as u128).saturating_mul(100) / total as u128).min(100) as u32,
        sampled_at_ms,
    })
}

#[cfg(windows)]
pub fn system_times() -> Option<SystemTimes> {
    use winapi::shared::minwindef::FILETIME;
    use winapi::um::processthreadsapi::GetSystemTimes;

    fn to_u64(value: FILETIME) -> u64 {
        ((value.dwHighDateTime as u64) << 32) | value.dwLowDateTime as u64
    }
    let mut idle: FILETIME = unsafe { std::mem::zeroed() };
    let mut kernel: FILETIME = unsafe { std::mem::zeroed() };
    let mut user: FILETIME = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
    if ok == 0 {
        return None;
    }
    Some(SystemTimes {
        idle: to_u64(idle),
        kernel: to_u64(kernel),
        user: to_u64(user),
    })
}

#[cfg(not(windows))]
pub fn system_times() -> Option<SystemTimes> {
    None
}

/// Working set of one process, in MiB. `None` when the process is gone or the
/// query is not permitted — never zero-by-default.
#[cfg(windows)]
pub fn process_working_set_mib(pid: u32) -> Option<u64> {
    use winapi::shared::minwindef::FALSE;
    use winapi::um::handleapi::CloseHandle;
    use winapi::um::processthreadsapi::OpenProcess;
    use winapi::um::psapi::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use winapi::um::winnt::PROCESS_QUERY_LIMITED_INFORMATION;

    if pid == 0 {
        return None;
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid) };
    if handle.is_null() {
        return None;
    }
    let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let ok = unsafe {
        GetProcessMemoryInfo(
            handle,
            &mut counters as *mut PROCESS_MEMORY_COUNTERS as *mut _,
            counters.cb,
        )
    };
    unsafe { CloseHandle(handle) };
    if ok == 0 {
        return None;
    }
    Some((counters.WorkingSetSize as u64 / MIB).max(1))
}

#[cfg(not(windows))]
pub fn process_working_set_mib(_pid: u32) -> Option<u64> {
    None
}

/// Convenience: measured memory status in MiB for the snapshot builder.
pub fn measured_memory() -> Option<MemoryStatus> {
    resource_guard::memory_status()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000_000;

    fn memory(total: u64, available: u64) -> MemoryStatus {
        MemoryStatus::from_bytes(
            (total - available) * MIB,
            (total - available + 4_096) * MIB,
            total * MIB,
            available * MIB,
        )
    }

    fn snapshot_with(
        total: u64,
        available: u64,
        commit_headroom: u64,
        gpus: Vec<GpuPressure>,
    ) -> ResourceSnapshot {
        let status = MemoryStatus {
            commit_used_mib: 20_000,
            commit_limit_mib: 20_000 + commit_headroom,
            available_commit_mib: commit_headroom,
            physical_total_mib: total,
            physical_available_mib: available,
        };
        build(SnapshotFacts {
            captured_at_ms: NOW,
            memory: Some(status),
            gpus,
            ..Default::default()
        })
    }

    fn gpu(total: u64, used: u64) -> GpuPressure {
        GpuPressure {
            name: "NVIDIA GeForce RTX 3050".into(),
            vendor: "nvidia".into(),
            dedicated_total_mib: Some(total),
            dedicated_used_mib: Some(used),
            dedicated_free_mib: Some(total.saturating_sub(used)),
            shared_total_mib: None,
            shared_used_mib: None,
            utilization_percent: None,
            level: PressureLevel::from_percent(percent(used, total), 75, 90, 97),
            source: MeasurementSource::NvidiaSmi,
            confidence: MeasurementConfidence::Reported,
            error: None,
        }
    }

    fn request(task: JobTask, estimate: ResourceEstimate) -> AdmissionRequest {
        AdmissionRequest {
            task,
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
            estimate,
        }
    }

    fn image_estimate() -> ResourceEstimate {
        estimate(
            JobTask::TextToImage,
            &JobScale::default(),
            Some("automatic1111"),
            None,
            None,
        )
    }

    #[test]
    fn percentages_are_clamped_and_zero_safe() {
        assert_eq!(percent(0, 0), None);
        assert_eq!(percent(5, 10), Some(50));
        assert_eq!(percent(10, 10), Some(100));
        assert_eq!(percent(u64::MAX, u64::MAX), Some(100));
        assert_eq!(percent(u64::MAX, 1), Some(100));
    }

    #[test]
    fn pressure_bands_are_independent_and_unknown_when_missing() {
        assert_eq!(
            PressureLevel::from_percent(None, 70, 85, 93),
            PressureLevel::Unknown
        );
        assert_eq!(
            PressureLevel::from_percent(Some(10), 70, 85, 93),
            PressureLevel::Normal
        );
        assert_eq!(
            PressureLevel::from_percent(Some(70), 70, 85, 93),
            PressureLevel::Moderate
        );
        assert_eq!(
            PressureLevel::from_percent(Some(85), 70, 85, 93),
            PressureLevel::High
        );
        assert_eq!(
            PressureLevel::from_percent(Some(93), 70, 85, 93),
            PressureLevel::Critical
        );
    }

    #[test]
    fn missing_memory_leaves_every_counter_unknown_not_zero() {
        let snapshot = build(SnapshotFacts {
            captured_at_ms: NOW,
            ..Default::default()
        });
        assert_eq!(snapshot.memory.total_mib, None);
        assert_eq!(snapshot.commit.headroom_mib, None);
        assert_eq!(snapshot.memory.level, PressureLevel::Unknown);
        assert_eq!(snapshot.commit.level, PressureLevel::Unknown);
        assert_eq!(snapshot.confidence, MeasurementConfidence::Unknown);
        assert!(snapshot.errors.iter().any(|error| error.contains("GPU")));
    }

    #[test]
    fn snapshot_memory_and_commit_are_computed_in_mib() {
        let snapshot = snapshot_with(15_872, 3_000, 9_000, vec![gpu(4_096, 2_048)]);
        assert_eq!(snapshot.memory.total_mib, Some(15_872));
        assert_eq!(snapshot.memory.available_mib, Some(3_000));
        assert_eq!(snapshot.memory.used_mib, Some(12_872));
        assert_eq!(snapshot.memory.pressure_percent, Some(81));
        assert_eq!(snapshot.memory.level, PressureLevel::Moderate);
        assert_eq!(snapshot.commit.headroom_mib, Some(9_000));
        assert_eq!(snapshot.commit.level, PressureLevel::Normal);
        assert_eq!(snapshot.gpus.len(), 1);
        assert_eq!(
            snapshot.primary_gpu().unwrap().dedicated_free_mib,
            Some(2_048)
        );
    }

    #[test]
    fn cim_adapter_without_usage_derives_it_from_free_and_stays_estimated() {
        let gpu = GpuSnapshot {
            name: "Intel UHD".into(),
            vendor: "intel".into(),
            vram_total_mib: Some(4_096),
            vram_used_mib: None,
            vram_free_mib: Some(3_096),
            driver: None,
            source: "windows_cim".into(),
            confidence: HardwareConfidence::Low,
        };
        let pressure = gpu_pressure_from_snapshot(&gpu);
        assert_eq!(pressure.dedicated_used_mib, Some(1_000));
        assert_eq!(pressure.dedicated_free_mib, Some(3_096));
        assert_eq!(pressure.confidence, MeasurementConfidence::Estimated);
        assert_eq!(pressure.shared_total_mib, None);
        assert_eq!(pressure.shared_used_mib, None);
    }

    #[test]
    fn no_dedicated_gpu_reading_is_never_a_primary_gpu() {
        let gpu = GpuPressure {
            name: "Unknown".into(),
            vendor: "unknown".into(),
            dedicated_total_mib: None,
            ..Default::default()
        };
        let snapshot = build(SnapshotFacts {
            captured_at_ms: NOW,
            memory: Some(memory(16_000, 8_000)),
            gpus: vec![gpu],
            ..Default::default()
        });
        assert!(snapshot.primary_gpu().is_none());
    }

    #[test]
    fn cpu_utilization_needs_two_samples_and_clamps() {
        let first = utilization_between((0, 0, 0), (0, 0, 0), NOW);
        assert_eq!(first, None, "zero deltas cannot produce a percentage");
        let value = utilization_between((100, 200, 100), (150, 260, 140), NOW).unwrap();
        // kernel includes idle: total = 60 + 40 = 100 ticks, busy = 50.
        assert_eq!(value.percent, 50);
        assert_eq!(value.sampled_at_ms, NOW);
        assert!(utilization_between((200, 300, 200), (100, 100, 100), NOW).is_none());
    }

    #[test]
    fn cache_serves_repeat_reads_and_marks_staleness() {
        let mut cache = PressureCache::new();
        assert!(cache.cached(NOW, SNAPSHOT_REUSE_MS).is_none());
        let snapshot = snapshot_with(16_000, 8_000, 8_000, vec![gpu(4_096, 1_024)]);
        cache.store(&snapshot);
        let reused = cache.cached(NOW + 1_000, SNAPSHOT_REUSE_MS).unwrap();
        assert!(!reused.stale);
        assert_eq!(reused.age_ms, 1_000);
        assert!(
            cache
                .cached(NOW + SNAPSHOT_REUSE_MS + 1, SNAPSHOT_REUSE_MS)
                .is_none()
        );
        let old = cache.cached(NOW + SNAPSHOT_STALE_MS + 1, u64::MAX).unwrap();
        assert!(old.stale);
    }

    #[test]
    fn estimates_are_deterministic_and_scale_with_the_task() {
        let base = estimate(
            JobTask::TextToImage,
            &JobScale::default(),
            Some("automatic1111"),
            None,
            None,
        );
        let same = estimate(
            JobTask::TextToImage,
            &JobScale::default(),
            Some("automatic1111"),
            None,
            None,
        );
        assert_eq!(base, same);
        let bigger = estimate(
            JobTask::TextToImage,
            &JobScale {
                batch: Some(4),
                width: Some(2_048),
                height: Some(2_048),
                frames: None,
            },
            Some("automatic1111"),
            None,
            None,
        );
        assert!(bigger.ram_mib.unwrap() > base.ram_mib.unwrap());
        assert!(bigger.commit_mib.unwrap() > base.commit_mib.unwrap());
        assert!(bigger.vram_mib.unwrap() >= base.vram_mib.unwrap());
        // Capped so a wild input cannot produce an absurd requirement.
        assert!(bigger.vram_mib.unwrap() <= 3_800 * 250 / 100);
        assert_eq!(base.confidence, EstimateConfidence::Estimated);
    }

    #[test]
    fn a_reported_model_requirement_wins_and_is_labelled_reported() {
        let reported = estimate(
            JobTask::ImageTo3d,
            &JobScale::default(),
            Some("hunyuan3d"),
            Some(24_000),
            Some(3_600),
        );
        assert_eq!(reported.ram_mib, Some(24_000));
        assert_eq!(reported.vram_mib, Some(3_600));
        assert_eq!(reported.confidence, EstimateConfidence::Reported);
        assert!(
            reported
                .sources
                .iter()
                .any(|source| source.contains("model"))
        );
        // The engine estimate is still not silently dropped from the plan.
        assert!(reported.commit_mib.is_some());
    }

    #[test]
    fn an_unknown_task_footprint_is_unknown_not_zero() {
        let unknown = estimate(JobTask::TextToVideo, &JobScale::default(), None, None, None);
        assert_eq!(unknown.ram_mib, None);
        assert_eq!(unknown.vram_mib, None);
        assert_eq!(unknown.commit_mib, None);
        assert_eq!(unknown.confidence, EstimateConfidence::Unknown);
        assert!(!unknown.missing_inputs.is_empty());
        assert!(unknown.explanation.contains("No footprint"));
    }

    #[test]
    fn a_remote_provider_is_judged_without_local_headroom() {
        // No GPU reading, no commit counter: a cloud task still needs neither.
        let snapshot = build(SnapshotFacts {
            captured_at_ms: NOW,
            ..Default::default()
        });
        let mut cloud = request(JobTask::TextToImage, image_estimate());
        cloud.provider_id = "cloud.gemini.image".into();
        cloud.provider_label = "Gemini image".into();
        cloud.remote = true;
        cloud.ready = true;
        cloud.existing_gate = ExistingGate::NotApplicable;
        assert_eq!(admit(&snapshot, &cloud, NOW).state, AdmissionState::Safe);
        // A remote provider that is not configured is still blocked.
        cloud.ready = false;
        let blocked = admit(&snapshot, &cloud, NOW);
        assert_eq!(blocked.state, AdmissionState::Blocked);
        assert_eq!(blocked.blockers[0].kind, BlockerKind::ProviderOffline);
        // A remote task never bypasses the existing gate either.
        cloud.ready = true;
        cloud.existing_gate = ExistingGate::Refused("not permitted".into());
        assert_eq!(admit(&snapshot, &cloud, NOW).state, AdmissionState::Blocked);
    }

    #[test]
    fn prompt_generation_needs_no_local_engine() {
        let prompt = estimate(
            JobTask::PromptGeneration,
            &JobScale::default(),
            None,
            None,
            None,
        );
        assert!(!prompt.explanation.is_empty());
        let snapshot = snapshot_with(16_000, 8_000, 8_000, vec![gpu(4_096, 0)]);
        let mut request = request(JobTask::PromptGeneration, prompt);
        request.provider_id = "cloud.openai.chat".into();
        request.provider_label = "OpenAI".into();
        let admission = admit(&snapshot, &request, NOW + 1_000);
        assert_eq!(admission.state, AdmissionState::Safe);
    }

    #[test]
    fn safe_requires_headroom_not_just_a_passing_gate() {
        let snapshot = snapshot_with(16_000, 8_000, 30_000, vec![gpu(6_144, 2_000)]);
        let admission = admit(
            &snapshot,
            &request(JobTask::TextToImage, image_estimate()),
            NOW,
        );
        assert_eq!(admission.state, AdmissionState::Safe);
        assert!(admission.blockers.is_empty());
        assert!(admission.explanation.contains("can run"));
    }

    #[test]
    fn low_commit_headroom_waits_even_when_ram_is_fine() {
        let snapshot = snapshot_with(16_000, 8_000, 4_000, vec![gpu(4_096, 500)]);
        let admission = admit(
            &snapshot,
            &request(JobTask::TextToImage, image_estimate()),
            NOW,
        );
        assert_eq!(admission.state, AdmissionState::WaitForResources);
        assert_eq!(admission.blockers[0].kind, BlockerKind::InsufficientCommit);
        assert!(
            admission.blockers[0].required_mib.unwrap()
                > admission.blockers[0].available_mib.unwrap()
        );
    }

    #[test]
    fn low_free_vram_waits_with_the_gpu_named() {
        let snapshot = snapshot_with(16_000, 8_000, 30_000, vec![gpu(4_096, 3_900)]);
        let admission = admit(
            &snapshot,
            &request(JobTask::TextToImage, image_estimate()),
            NOW,
        );
        assert_eq!(admission.state, AdmissionState::WaitForResources);
        assert_eq!(admission.blockers[0].kind, BlockerKind::InsufficientVram);
        assert!(admission.blockers[0].detail.contains("RTX 3050"));
    }

    #[test]
    fn missing_gpu_measurement_makes_a_gpu_task_unknown() {
        let snapshot = snapshot_with(16_000, 8_000, 30_000, Vec::new());
        let admission = admit(
            &snapshot,
            &request(JobTask::TextToImage, image_estimate()),
            NOW,
        );
        assert_eq!(admission.state, AdmissionState::Unknown);
        assert!(
            admission
                .blockers
                .iter()
                .any(|blocker| blocker.kind == BlockerKind::MeasurementUnavailable)
        );
        assert!(
            admission.explanation.to_lowercase().contains("gpu")
                || admission.explanation.to_lowercase().contains("dedicated")
        );
    }

    #[test]
    fn an_existing_gate_refusal_can_never_become_safe() {
        let snapshot = snapshot_with(16_000, 12_000, 30_000, vec![gpu(4_096, 0)]);
        let mut request = request(JobTask::TextToImage, image_estimate());
        request.existing_gate = ExistingGate::Refused("needs 18432 MiB".into());
        let admission = admit(&snapshot, &request, NOW);
        assert_eq!(admission.state, AdmissionState::Blocked);
        assert_eq!(
            admission.blockers[0].kind,
            BlockerKind::ExistingGateRejected
        );
        assert!(admission.blockers[0].detail.contains("18432"));
    }

    #[test]
    fn a_stale_snapshot_cannot_justify_safe() {
        let snapshot = snapshot_with(16_000, 12_000, 30_000, vec![gpu(4_096, 0)]);
        let admission = admit(
            &snapshot,
            &request(JobTask::TextToImage, image_estimate()),
            NOW + SNAPSHOT_STALE_MS + 1,
        );
        assert_eq!(admission.state, AdmissionState::Unknown);
        assert_eq!(admission.blockers[0].kind, BlockerKind::SnapshotStale);
        assert!(admission.snapshot_stale);
    }

    #[test]
    fn another_heavy_workload_waits() {
        let mut snapshot = snapshot_with(16_000, 12_000, 30_000, vec![gpu(4_096, 0)]);
        snapshot.heavy_work_active = true;
        snapshot.active_jobs = 1;
        let admission = admit(
            &snapshot,
            &request(JobTask::TextToImage, image_estimate()),
            NOW,
        );
        assert_eq!(admission.state, AdmissionState::WaitForResources);
        assert_eq!(admission.blockers[0].kind, BlockerKind::HeavyWorkloadActive);
    }

    #[test]
    fn busy_and_offline_providers_are_distinct() {
        let snapshot = snapshot_with(16_000, 12_000, 30_000, vec![gpu(4_096, 0)]);
        let mut busy = request(JobTask::TextToImage, image_estimate());
        busy.busy = true;
        let admission = admit(&snapshot, &busy, NOW);
        assert_eq!(admission.state, AdmissionState::WaitForResources);
        assert_eq!(admission.blockers[0].kind, BlockerKind::ProviderBusy);

        let mut offline = request(JobTask::TextToImage, image_estimate());
        offline.ready = false;
        offline.startable = false;
        let admission = admit(&snapshot, &offline, NOW);
        assert_eq!(admission.state, AdmissionState::Blocked);
        assert_eq!(admission.blockers[0].kind, BlockerKind::ProviderOffline);

        // An idle demand-start engine is a warning, not a refusal.
        let mut idle = request(JobTask::TextToImage, image_estimate());
        idle.ready = false;
        idle.startable = true;
        let admission = admit(&snapshot, &idle, NOW);
        assert_eq!(admission.state, AdmissionState::SafeWithWarning);
        assert_eq!(admission.blockers[0].kind, BlockerKind::ProviderOffline);
    }

    #[test]
    fn unsupported_and_already_running_are_answered_directly() {
        let snapshot = snapshot_with(16_000, 12_000, 30_000, vec![gpu(4_096, 0)]);
        let mut unsupported = request(JobTask::LodGeneration, image_estimate());
        unsupported.task_supported = false;
        assert_eq!(
            admit(&snapshot, &unsupported, NOW).state,
            AdmissionState::Unsupported
        );
        let mut running = request(JobTask::TextToImage, image_estimate());
        running.already_running = true;
        assert_eq!(
            admit(&snapshot, &running, NOW).state,
            AdmissionState::AlreadyRunning
        );
    }

    #[test]
    fn critical_pressure_waits_but_high_pressure_only_warns() {
        let mut critical = snapshot_with(16_000, 8_000, 30_000, vec![gpu(4_096, 0)]);
        critical.memory.level = PressureLevel::Critical;
        let admission = admit(
            &critical,
            &request(JobTask::TextToImage, image_estimate()),
            NOW,
        );
        assert_eq!(admission.state, AdmissionState::WaitForResources);
        assert_eq!(admission.blockers[0].kind, BlockerKind::PressureCritical);

        let mut high = snapshot_with(16_000, 8_000, 30_000, vec![gpu(4_096, 0)]);
        high.memory.level = PressureLevel::High;
        let admission = admit(&high, &request(JobTask::TextToImage, image_estimate()), NOW);
        assert_eq!(admission.state, AdmissionState::SafeWithWarning);
        assert_eq!(admission.blockers[0].kind, BlockerKind::PressureHigh);
    }

    #[test]
    fn queue_holds_one_ready_slot_and_never_executes() {
        let snapshot = snapshot_with(16_000, 12_000, 30_000, vec![gpu(4_096, 0)]);
        let mut queue = ReviewQueue::new();
        let first = queue
            .enqueue(
                request(JobTask::TextToImage, image_estimate()),
                &snapshot,
                NOW,
            )
            .unwrap();
        assert_eq!(first.state, QueueState::ReadyForReview);
        let second = queue
            .enqueue(
                request(JobTask::TextToImage, image_estimate()),
                &snapshot,
                NOW,
            )
            .unwrap();
        assert_eq!(second.state, QueueState::WaitingForResources);
        assert_eq!(second.blockers[0].kind, BlockerKind::HeavyWorkloadActive);
        // Nothing was started: the queue holds no engine handles at all.
        assert_eq!(queue.len(), 2);
        assert!(!queue.is_empty());
    }

    #[test]
    fn queue_states_follow_admission_and_cancellation() {
        let low = snapshot_with(16_000, 8_000, 4_000, vec![gpu(4_096, 500)]);
        let mut queue = ReviewQueue::new();
        let entry = queue
            .enqueue(request(JobTask::TextToImage, image_estimate()), &low, NOW)
            .unwrap();
        assert_eq!(entry.state, QueueState::WaitingForResources);
        assert!(queue.cancel(&entry.id, NOW + 10));
        assert!(!queue.cancel(&entry.id, NOW + 20));
        let views = queue.views();
        assert_eq!(views[0].state, QueueState::Cancelled);
        assert!(queue.remove(&entry.id));
        assert!(queue.is_empty());
    }

    #[test]
    fn queue_is_bounded() {
        let snapshot = snapshot_with(16_000, 12_000, 30_000, vec![gpu(4_096, 0)]);
        let mut queue = ReviewQueue::new();
        for _ in 0..MAX_REVIEW_ENTRIES {
            assert!(
                queue
                    .enqueue(
                        request(JobTask::ImageToImage, image_estimate()),
                        &snapshot,
                        NOW
                    )
                    .is_ok()
            );
        }
        assert_eq!(
            queue.enqueue(
                request(JobTask::ImageToImage, image_estimate()),
                &snapshot,
                NOW
            ),
            Err(QueueError::Full)
        );
    }

    #[test]
    fn admission_serializes_with_snake_case_states_and_camel_case_fields() {
        let snapshot = snapshot_with(16_000, 8_000, 30_000, vec![gpu(6_144, 2_000)]);
        let admission = admit(
            &snapshot,
            &request(JobTask::TextToImage, image_estimate()),
            NOW,
        );
        let json = serde_json::to_value(&admission).unwrap();
        assert_eq!(json["state"], "safe");
        assert_eq!(json["estimate"]["confidence"], "estimated");
        assert_eq!(json["snapshotStale"], false);
        assert_eq!(json["providerId"], "local.a1111");
        let queue_state = serde_json::to_value(QueueState::ReadyForReview).unwrap();
        assert_eq!(queue_state, "ready_for_review");
    }

    #[test]
    fn no_admission_path_returns_safe_with_unknown_measurements() {
        // Every unknown combination must stay Unknown/Waiting, never Safe.
        let unknown = build(SnapshotFacts {
            captured_at_ms: NOW,
            ..Default::default()
        });
        let admission = admit(
            &unknown,
            &request(JobTask::TextToImage, image_estimate()),
            NOW,
        );
        assert_ne!(admission.state, AdmissionState::Safe);
        assert_ne!(admission.state, AdmissionState::SafeWithWarning);
        let mut unknown_estimate = request(
            JobTask::TextToImage,
            estimate(JobTask::TextToImage, &JobScale::default(), None, None, None),
        );
        unknown_estimate.existing_gate = ExistingGate::NotApplicable;
        let admission = admit(
            &snapshot_with(16_000, 12_000, 30_000, vec![gpu(4_096, 0)]),
            &unknown_estimate,
            NOW,
        );
        assert_eq!(admission.state, AdmissionState::Unknown);
        assert_eq!(
            admission.blockers[0].kind,
            BlockerKind::ModelRequirementsUnknown
        );
    }
}
