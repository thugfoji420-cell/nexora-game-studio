use crate::model3d_validation::ModelFormat;
use crate::project::ProjectState;
use base64::{Engine, engine::general_purpose::STANDARD as BASE64_STANDARD};
use reqwest::blocking::Client;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};
use thiserror::Error;
use uuid::Uuid;

pub const HUNYUAN_JOB_TYPE: &str = "hunyuan.generate";
pub const HUNYUAN_PROFILE_ID: &str = "foundation.hunyuan.v1";
/// The provider id every 3D job is created and validated against. Named here so
/// routing, the planner and the job engine cannot drift apart.
pub const HUNYUAN_PROVIDER_ID: &str = "local.hunyuan";

pub const HUNYUAN_BASE_URL: &str = "http://127.0.0.1:8081";

/// How long the wait sleeps between status checks. A cold 20-step job can run
/// for 45 minutes, so 5 s is frequent enough without hammering the GPU box.
const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// Where the local server listens and how often to poll it.
///
/// One seam, resolved once per wait. `start_or_resume` and `live_server_job`
/// already take the URL as an argument, so the only test that needs an override
/// is the one that drives the whole worker through `jobs::tick` — which cannot
/// be handed a URL. The cadence travels with the URL because it is test data:
/// a mock that answers two polls should not cost two 5 s sleeps, and gating it
/// on `cfg!(test)` would leave the shipped cadence as the one thing never
/// exercised.
fn server_endpoint() -> (String, std::time::Duration) {
    #[cfg(test)]
    {
        if let Some(endpoint) = TEST_ENDPOINT.with(|slot| slot.borrow().clone()) {
            return endpoint;
        }
    }
    (HUNYUAN_BASE_URL.to_string(), POLL_INTERVAL)
}

#[cfg(test)]
thread_local! {
    /// Set only by [`TestEndpoint`], and only on the thread that runs the job
    /// body: `jobs::tick` executes bodies inline. A job moved onto a spawned
    /// runner would miss this override and talk to the real endpoint.
    static TEST_ENDPOINT: std::cell::RefCell<Option<(String, std::time::Duration)>> =
        const { std::cell::RefCell::new(None) };
}

/// Points this thread's next wait at a mock server, with a cadence that polls a
/// mock several times inside a test. Clears the override on drop, including
/// when an assertion fails mid-job.
#[cfg(test)]
struct TestEndpoint;

#[cfg(test)]
impl TestEndpoint {
    fn at(base_url: &str) -> Self {
        let endpoint = (base_url.to_string(), std::time::Duration::from_millis(20));
        TEST_ENDPOINT.with(|slot| *slot.borrow_mut() = Some(endpoint));
        Self
    }
}

#[cfg(test)]
impl Drop for TestEndpoint {
    fn drop(&mut self) {
        TEST_ENDPOINT.with(|slot| *slot.borrow_mut() = None);
    }
}

/// Staged mesh: the downloaded result of an attempt, written before the database
/// commit so a retry can adopt the exact bytes instead of regenerating them.
const STAGED_MODEL: &str = "output.glb";

/// Server-side generation id, persisted as soon as `/send` returns it. Hunyuan3D
/// keeps rendering after our worker dies, so a retry polls this uid instead of
/// starting a second multi-minute job.
const PENDING_UID: &str = "pending.json";

/// Proof that this job has already asked the server for an inference.
///
/// [`PENDING_UID`] is only a resume pointer: [`live_server_job`] deletes it once
/// the server has forgotten the uid, because polling a dead job is pointless.
/// That deletion would otherwise erase the only trace that a GPU run was already
/// paid for, and the next attempt would submit a fresh `/send`. This marker
/// outlives the pointer, so a later attempt of the same job can still tell
/// "resume or adopt" from "start generation two".
const ATTEMPT_MARKER: &str = "attempt.json";

/// The `Hunyuan3D` checkpoint the managed runtime is configured to serve.
///
/// The server's `/health` reports device and VRAM but not which model it loaded,
/// so provenance records this declared pipeline identity instead of pretending a
/// value was observed. `generation_settings_json` carries `modelIdentitySource`
/// so a reader can tell a declared model from a verified one.
pub const HUNYUAN_MODEL_IDENTIFIER: &str = "tencent/Hunyuan3D-2mini";

/// Why an attempt of a 3D job refused to submit: one job buys one generation.
pub const ONE_ATTEMPT_POLICY: &str = "one job buys one generation";

const MAX_PROMPT_CHARS: usize = 2000;
const MAX_SOURCE_BYTES: u64 = 40 * 1024 * 1024;
const MAX_SOURCE_PIXELS: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HunyuanMode {
    #[serde(rename = "text_to_3d")]
    TextTo3d,
    #[serde(rename = "image_to_3d")]
    ImageTo3d,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HunyuanGenerationRequest {
    pub schema_version: u32,
    pub mode: HunyuanMode,
    pub prompt: String,
    pub negative_prompt: Option<String>,
    pub source_asset_id: Option<String>,
    pub profile: String,
    pub quality: String,
    pub seed: Option<i64>,
    pub output_format: String,
    pub generate_texture: Option<bool>,
}

impl HunyuanGenerationRequest {
    pub fn normalize(mut self) -> Result<Self, HunyuanError> {
        self.prompt = self.prompt.trim().to_owned();
        self.negative_prompt = self.negative_prompt.map(|value| value.trim().to_owned());
        let source_valid = match self.mode {
            HunyuanMode::TextTo3d => self.source_asset_id.is_none(),
            HunyuanMode::ImageTo3d => self.source_asset_id.as_deref().is_some_and(valid_uuid),
        };
        if self.schema_version != 1
            || !source_valid
            || self.prompt.is_empty()
            || self.prompt.chars().count() > MAX_PROMPT_CHARS
            || self
                .negative_prompt
                .as_ref()
                .is_some_and(|value| value.chars().count() > MAX_PROMPT_CHARS)
            || self.profile != HUNYUAN_PROFILE_ID
            || !matches!(self.quality.as_str(), "draft" | "standard" | "high")
            || self.seed.is_some_and(|seed| seed < 0)
            || self.output_format != "glb"
        {
            return Err(HunyuanError::InvalidRequest(
                "request is outside hunyuan generation v1 bounds".into(),
            ));
        }
        Ok(self)
    }

    /// Whether the caller asked for texture generation. Defaults to true so
    /// Hunyuan paints the mesh with the concept image; explicit false turns
    /// painting off (e.g. geometry-only iteration).
    pub fn texture_requested(&self) -> Option<bool> {
        self.generate_texture
    }
}

/// Quality presets mapped onto the Hunyuan3D server's shape parameters
/// (octree_resolution, num_inference_steps, guidance_scale, face_count).
/// The server defaults (128 octree, 5 steps) produce loose blobby geometry;
/// `high` is what AAA-grade output requires and is much slower on low-VRAM
/// GPUs (roughly 30-45 minutes for a 20-step job on 4 GB).
pub fn quality_params(quality: &str) -> (u32, u32, f64, u32) {
    match quality {
        "draft" => (128, 5, 5.0, 30_000),
        "high" => (256, 20, 5.5, 50_000),
        _ => (192, 10, 5.0, 40_000),
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HunyuanJobPayload {
    pub provider_id: String,
    pub provider_version: String,
    /// Declared model identity for provenance. `default` keeps payloads written
    /// before this field existed readable.
    #[serde(default)]
    pub model_identifier: Option<String>,
    pub request: HunyuanGenerationRequest,
}

pub fn validate_payload(payload: &HunyuanJobPayload) -> Result<(), HunyuanError> {
    if payload.provider_id.is_empty()
        || payload.provider_id.len() > 128
        || payload.provider_version.is_empty()
        || payload.provider_version.len() > 64
    {
        return Err(HunyuanError::InvalidRequest(
            "invalid hunyuan provider identity".into(),
        ));
    }
    payload.request.clone().normalize()?;
    Ok(())
}

#[derive(Clone, Debug)]
pub struct SourceImage {
    _bytes: Vec<u8>,
}

pub fn resolve_source(
    project: &ProjectState,
    request: &HunyuanGenerationRequest,
) -> Result<Option<SourceImage>, HunyuanError> {
    let Some(id) = request.source_asset_id.as_deref() else {
        return Ok(None);
    };
    let (path, registered_size, registered_checksum): (String, u64, String) = project.db.lock().unwrap().query_row(
        "SELECT managed_master_path,file_size,checksum FROM assets WHERE asset_id=?1 AND project_id=?2 AND status='ready' AND media_kind='image' AND (COALESCE(source_type, '') <> 'generated' OR EXISTS (SELECT 1 FROM asset_approvals WHERE asset_id=assets.asset_id AND status='approved'))",
        rusqlite::params![id, project.manifest.project_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).map_err(|_| HunyuanError::InvalidRequest("sourceAssetId must reference a READY image in the current project".into()))?;
    let canonical = dunce::canonicalize(path)
        .map_err(|_| HunyuanError::InvalidRequest("source image master is missing".into()))?;
    let masters = dunce::canonicalize(project.root.join("assets").join("masters"))?;
    let metadata = fs::metadata(&canonical)?;
    if !canonical.starts_with(&masters)
        || !metadata.is_file()
        || metadata.len() != registered_size
        || metadata.len() == 0
        || metadata.len() > MAX_SOURCE_BYTES
    {
        return Err(HunyuanError::InvalidRequest(
            "source image is not an intact bounded managed master".into(),
        ));
    }
    let mut bytes = Vec::with_capacity(registered_size as usize);
    fs::File::open(&canonical)?
        .take(MAX_SOURCE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 != registered_size
        || format!("{:x}", Sha256::digest(&bytes)) != registered_checksum.to_ascii_lowercase()
    {
        return Err(HunyuanError::InvalidRequest(
            "source image size or checksum integrity failed".into(),
        ));
    }
    let (width, height) = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .map_err(|_| HunyuanError::InvalidRequest("source image format is not recognized".into()))?
        .into_dimensions()
        .map_err(|_| HunyuanError::InvalidRequest("source image dimensions are invalid".into()))?;
    if width == 0
        || height == 0
        || u64::from(width)
            .checked_mul(u64::from(height))
            .is_none_or(|pixels| pixels > MAX_SOURCE_PIXELS)
    {
        return Err(HunyuanError::InvalidRequest(
            "source image exceeds the 64 megapixel workload bound".into(),
        ));
    }
    image::load_from_memory(&bytes)
        .map_err(|_| HunyuanError::InvalidRequest("source image is not fully decodable".into()))?;
    Ok(Some(SourceImage { _bytes: bytes }))
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HunyuanGenerationResult {
    pub job_id: String,
    pub status: String,
    pub asset_ids: Vec<String>,
    pub error_message: Option<String>,
}

pub fn get_result(
    project: &ProjectState,
    job_id: &str,
) -> Result<HunyuanGenerationResult, HunyuanError> {
    if !valid_uuid(job_id) {
        return Err(HunyuanError::InvalidRequest("invalid job id".into()));
    }
    let db = project.db.lock().unwrap();
    let status = db
        .query_row(
            "SELECT status FROM jobs WHERE job_id=?1 AND job_type='hunyuan.generate'",
            [job_id],
            |row| row.get(0),
        )
        .map_err(HunyuanError::Database)?;
    let mut statement = db
        .prepare(
            "SELECT asset_id FROM asset_provenance WHERE generating_job_id=?1 ORDER BY asset_id",
        )
        .map_err(HunyuanError::Database)?;
    let asset_ids = statement
        .query_map([job_id], |row| row.get(0))
        .map_err(HunyuanError::Database)?
        .collect::<Result<Vec<String>, _>>()
        .map_err(HunyuanError::Database)?;
    Ok(HunyuanGenerationResult {
        job_id: job_id.into(),
        status,
        asset_ids,
        error_message: None,
    })
}

fn valid_uuid(value: &str) -> bool {
    Uuid::parse_str(value).is_ok_and(|uuid| uuid.to_string() == value)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

pub fn run_hunyuan_generation(
    project: &ProjectState,
    job_id: &str,
    owner: &str,
    payload: &HunyuanJobPayload,
) -> Result<HunyuanGenerationResult, HunyuanError> {
    // Resolve source image if needed
    if let HunyuanMode::ImageTo3d = payload.request.mode {
        resolve_source(project, &payload.request)?;
    }

    // Create job output directory
    let job_output_dir = project
        .root
        .join(".nexora")
        .join("jobs")
        .join(job_id)
        .join("hunyuan_generation");
    fs::create_dir_all(&job_output_dir)?;

    // Resume or adopt before spending anything: an interrupted attempt may
    // already have committed its asset, may have downloaded the mesh without
    // committing it, or may have left a server job that is still rendering.
    if let Some(result) = adopt_finished_attempt(project, job_id, payload, &job_output_dir)? {
        return Ok(result);
    }

    // Park A1111 for the duration (the guard nests inside batch-level guards
    // and relaunches A1111 when the last generation finishes). Only a run that
    // actually generates parks it: resume and adoption stay invisible.
    let _gpu_guard = crate::gpu_guard::GenerationGuard::acquire();

    // Get the source asset path for ImageTo3d
    let input_path = if let HunyuanMode::ImageTo3d = payload.request.mode {
        let Some(source_asset_id) = &payload.request.source_asset_id else {
            return Err(HunyuanError::InvalidRequest(
                "source_asset_id required for image_to_3d".into(),
            ));
        };
        let db = project.db.lock().unwrap();
        db.query_row(
            "SELECT managed_master_path FROM assets WHERE asset_id=?1 AND project_id=?2 AND status='ready' AND media_kind='image' AND (COALESCE(source_type, '') <> 'generated' OR EXISTS (SELECT 1 FROM asset_approvals WHERE asset_id=assets.asset_id AND status='approved'))",
            rusqlite::params![source_asset_id, project.manifest.project_id],
            |row| row.get::<_, String>(0),
        ).map_err(|_| HunyuanError::InvalidRequest("source asset not found".into()))?
    } else {
        String::new() // TextTo3d doesn't need source image
    };

    let input_path_buf = if !input_path.is_empty() {
        Some(PathBuf::from(input_path))
    } else {
        None
    };

    // Call Hunyuan API. Per-request timeouts are mandatory: the Hunyuan
    // server can crash mid-response (observed on 4 GB GPUs during mesh
    // export), and without a total timeout the worker blocks forever in a
    // socket read, freezing the job at its last progress step.
    let client = Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        // 30 min: texture painting (delight + 6-view multiview + bake) on a
        // 4 GB GPU with CPU offload can exceed the previous 15 min limit.
        .timeout(std::time::Duration::from_secs(30 * 60))
        .build()
        .map_err(|e| HunyuanError::InvalidRequest(format!("http client: {e}")))?;
    let (base_url, poll_interval) = server_endpoint();
    // Reuse the server job a previous attempt started while it is still alive;
    // only ask the GPU to start over when the server has forgotten it. The
    // submit blocks inside the server's queue — there is no liveness write to be
    // had here, and none is needed: the runner's keeper renews the lease every
    // 5 s for as long as this body runs (`jobs::with_lease_keepalive`).
    // One reasoning trip, not a guess: `attempt_count` is the worker's own claim
    // counter, incremented when this body was claimed. Attempt 1 may submit;
    // every later attempt of the same job (a lease-expired rerun, an interrupted
    // worker) may only resume a live uid or adopt a staged mesh.
    let attempt_number: u32 = project
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT attempt_count FROM jobs WHERE job_id=?1",
            [job_id],
            |row| row.get(0),
        )
        .unwrap_or(0);
    let allow_fresh_submission = attempt_number <= 1;
    let uid = start_or_resume(
        &client,
        &base_url,
        payload,
        &job_output_dir,
        input_path_buf,
        allow_fresh_submission,
    )?;

    // Poll for completion
    let mut status = String::from("pending");
    let mut asset_ids = Vec::new();
    let mut error_message: Option<String> = None;

    let start_time = std::time::Instant::now();
    // Shape generation on low-VRAM GPUs (4 GB) can take 30-45 minutes for a
    // 20-step job, so allow up to 90 minutes before giving up.
    let max_poll_duration = std::time::Duration::from_secs(90 * 60);
    let mut last_progress_update = std::time::Instant::now();
    let mut poll_failures: u32 = 0;

    while status == "pending" || status == "processing" {
        if start_time.elapsed() > max_poll_duration {
            return Err(HunyuanError::Unavailable(
                "Hunyuan3D generation timed out after 90 minutes".into(),
            ));
        }

        // Keep the UI informed: scale progress 5% -> 85% across the expected
        // generation window so the job does not look stuck at 5%.
        //
        // This is progress, not liveness. The job's lease is renewed by the
        // runner's keeper (`jobs::with_lease_keepalive`, every 5 s) for as long
        // as the body runs, so a cold model load that writes nothing for
        // minutes — or a slow shape step between these writes — cannot expire
        // it. Nothing here may become load-bearing for the lease.
        if last_progress_update.elapsed() >= std::time::Duration::from_secs(15) {
            let elapsed_ms = start_time.elapsed().as_millis() as i64;
            let window_ms = 45 * 60 * 1000; // expected duration on low-VRAM hardware
            let scaled = 5 + ((elapsed_ms * 80) / window_ms).min(80);
            let _ = project.db.lock().unwrap().execute(
                "UPDATE jobs SET progress=?1, updated_at_ms=?2 WHERE job_id=?3 AND status='running' AND owner_token=?4",
                rusqlite::params![{ scaled }, now_ms(), job_id, owner],
            );
            last_progress_update = std::time::Instant::now();
        }

        // Check cancellation
        let cancelled = {
            let db = project.db.lock().unwrap();
            db.query_row(
                "SELECT cancellation_requested FROM jobs WHERE job_id=?1",
                [job_id],
                |row| row.get::<_, bool>(0),
            )
            .unwrap_or(true)
        };
        if cancelled {
            return Err(HunyuanError::InvalidRequest("Job cancelled".into()));
        }

        std::thread::sleep(poll_interval);
        // The status poll is best-effort: a transient failure (server busy,
        // brief crash-restart) must not kill the job, but a persistently dead
        // server should. Timeouts on the client bound each attempt.
        let status_json: serde_json::Value = match client
            .get(format!("{base_url}/status/{}", uid))
            .send()
            .and_then(|r| r.error_for_status())
            .and_then(|r| r.json())
        {
            Ok(value) => value,
            Err(error) => {
                poll_failures += 1;
                eprintln!(
                    "[hunyuan-job {job_id}] /status failed ({poll_failures} consecutive): {error}"
                );
                // ~2 minutes of consecutive failures means the server is gone
                // (observed crash during mesh export on 4 GB GPUs).
                if poll_failures >= 24 || start_time.elapsed() > max_poll_duration {
                    return Err(HunyuanError::Unavailable(format!(
                        "Hunyuan3D unreachable during generation ({} consecutive poll failures): {error}",
                        poll_failures
                    )));
                }
                continue;
            }
        };
        poll_failures = 0;
        status = status_json["status"]
            .as_str()
            .unwrap_or("unknown")
            .to_string();

        if status == "completed" {
            // Download the result
            let model_b64 = status_json["model_base64"]
                .as_str()
                .ok_or_else(|| HunyuanError::InvalidRequest("No model in response".into()))?;
            let model_bytes = BASE64_STANDARD.decode(model_b64)?;
            asset_ids.push(commit_generated_model(
                project,
                job_id,
                payload,
                &model_bytes,
                &job_output_dir,
            )?);
        } else if status == "failed" {
            error_message = status_json["error"].as_str().map(|s| s.to_string());
            break;
        }
    }

    if status == "failed" {
        return Err(HunyuanError::Unavailable(
            error_message.unwrap_or_else(|| "Hunyuan generation failed".into()),
        ));
    }

    Ok(HunyuanGenerationResult {
        job_id: job_id.to_string(),
        status: "completed".to_string(),
        asset_ids,
        error_message: None,
    })
}

/// Persist a finished generation as a project asset, exactly once.
///
/// The mesh is staged in the job directory *before* the database commit, so an
/// interruption inside the commit leaves bytes the next attempt adopts (see
/// [`adopt_finished_attempt`]) instead of a lost generation.
///
/// The job row is deliberately untouched: completing or failing a job belongs to
/// the worker that owns it (`jobs::tick`), so exactly one transition reports the
/// row done.
fn commit_generated_model(
    project: &ProjectState,
    job_id: &str,
    payload: &HunyuanJobPayload,
    model_bytes: &[u8],
    job_output_dir: &Path,
) -> Result<String, HunyuanError> {
    let staged = job_output_dir.join(STAGED_MODEL);
    let staged_temporary = job_output_dir.join("output.glb.tmp");
    fs::write(&staged_temporary, model_bytes)?;
    fs::rename(&staged_temporary, &staged)?;
    // Once a master exists neither the staged copy nor the server pointer has
    // anything left to say — whether this attempt committed or lost the race.
    let clear_staging = || {
        let _ = fs::remove_file(&staged);
        let _ = fs::remove_file(job_output_dir.join(PENDING_UID));
    };

    let mut db = project.db.lock().unwrap();
    // Immediate, not deferred: the "already committed?" read and the insert are
    // one write-locked step. Two attempts of one job can genuinely overlap — a
    // worker whose lease expired while `/send` hung keeps running after
    // autopilot requeues the job — and under a deferred transaction both could
    // pass the check and mint two masters for one generation.
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if let Some(asset_id) = committed_asset_id(&tx, job_id)? {
        // The other attempt won the race: keep its master, drop ours.
        clear_staging();
        return Ok(asset_id);
    }

    let asset_id = Uuid::now_v7().to_string();
    let masters = project.root.join("assets").join("masters");
    fs::create_dir_all(&masters)?;
    let master_path = masters.join(format!("{asset_id}.glb"));
    let temp_path = masters.join(format!(".{asset_id}.glb.tmp"));
    fs::copy(&staged, &temp_path)?;
    fs::rename(&temp_path, &master_path)?;

    // Save to database
    let now = now_ms();
    let checksum = format!("{:x}", Sha256::digest(model_bytes));
    let (octree_resolution, num_inference_steps, guidance_scale, face_count) =
        quality_params(&payload.request.quality);
    tx.execute(
                "INSERT INTO assets (asset_id, project_id, original_filename, managed_master_path, file_size, checksum, imported_at_ms, status, source_type, media_kind, media_container, media_format, validation_level, model_metadata_schema_version, model_metadata_json) VALUES (?1,?2,'generated-model.glb',?3,?4,?5,?6,'ready','generated','model3d','GLB','glTF 2.0',?7,1,?8)",
                rusqlite::params![
                    asset_id,
                    project.manifest.project_id,
                    master_path.to_string_lossy(),
                    model_bytes.len() as u64,
                    checksum,
                    now,
                    "structural",
                    "{}"
                ],
            )?;
    tx.execute(
                "INSERT INTO asset_provenance (asset_id, parent_asset_id, source_type, provider_id, provider_version, model_identifier, provider_license_state, provider_license_ref, model_license_state, model_license_ref, commercial_use_allowed, prompt, negative_prompt, actual_seed, generation_settings_version, generation_settings_json, generating_job_id, generated_at_ms) VALUES (?1,?2,'generated',?3,?4,?5,'unknown',NULL,'unknown',NULL,NULL,?6,?7,?8,1,?9,?10,?11)",
                rusqlite::params![
                    asset_id,
                    payload.request.source_asset_id,
                    payload.provider_id,
                    payload.provider_version,
                    payload.model_identifier,
                    payload.request.prompt,
                    payload.request.negative_prompt,
                    payload.request.seed.unwrap_or(0),
                    serde_json::json!({
                        "schemaVersion": 1,
                        "mode": payload.request.mode,
                        "sourceAssetId": payload.request.source_asset_id,
                        "profile": payload.request.profile,
                        "quality": payload.request.quality,
                        // The shape parameters the server was actually asked for,
                        // not a re-derivation a later reader would have to trust.
                        "octreeResolution": octree_resolution,
                        "numInferenceSteps": num_inference_steps,
                        "guidanceScale": guidance_scale,
                        "faceCount": face_count,
                        "seed": payload.request.seed,
                        "generateTexture": payload.request.generate_texture.unwrap_or(true),
                        "outputFormat": payload.request.output_format,
                        "modelIdentifier": payload.model_identifier,
                        "modelIdentitySource": "pipeline-configuration",
                        "validationLevel": "structural"
                    }).to_string(),
                    job_id,
                    now
                ],
            )?;
    tx.commit()?;

    // The master is the record now; staging and the server pointer can go.
    clear_staging();
    Ok(asset_id)
}

/// The asset a previous attempt of this job already committed, if any.
///
/// One asset per generation: [`commit_generated_model`] admits exactly one, so a
/// job's provenance can name at most one master.
fn committed_asset_id(
    db: &rusqlite::Connection,
    job_id: &str,
) -> Result<Option<String>, HunyuanError> {
    db.query_row(
        "SELECT asset_id FROM asset_provenance WHERE generating_job_id=?1 ORDER BY asset_id LIMIT 1",
        [job_id],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .map_err(HunyuanError::Database)
}

/// Finish the job from whatever an interrupted attempt already produced.
///
/// Two things survive a dead worker: the committed asset (the attempt finished
/// but the row never reported it) and a staged mesh (the download landed but
/// the commit was cut short). Either one is a completed generation, so neither
/// may be thrown away and paid for again.
fn adopt_finished_attempt(
    project: &ProjectState,
    job_id: &str,
    payload: &HunyuanJobPayload,
    job_output_dir: &Path,
) -> Result<Option<HunyuanGenerationResult>, HunyuanError> {
    let completed = |asset_ids: Vec<String>| HunyuanGenerationResult {
        job_id: job_id.to_string(),
        status: "completed".to_string(),
        asset_ids,
        error_message: None,
    };
    let committed = {
        let db = project.db.lock().unwrap();
        committed_asset_id(&db, job_id)?
    };
    if let Some(asset_id) = committed {
        return Ok(Some(completed(vec![asset_id])));
    }
    let staged = job_output_dir.join(STAGED_MODEL);
    if !staged.exists() {
        return Ok(None);
    }
    let bytes = fs::read(&staged)?;
    if crate::model3d_validation::validate(&bytes, ModelFormat::Glb).is_err() {
        // A truncated leftover must not block the regeneration it needs.
        let _ = fs::remove_file(&staged);
        return Ok(None);
    }
    let asset_id = commit_generated_model(project, job_id, payload, &bytes, job_output_dir)?;
    Ok(Some(completed(vec![asset_id])))
}

/// The uid of a server job a previous attempt started, if it is still alive.
///
/// Hunyuan3D keeps rendering after the client goes away, so a crash late in a
/// 54-minute run resumes in seconds by polling the original uid. A server job
/// that failed or is unknown is forgotten: only a fresh run can fix those.
fn live_server_job(client: &Client, base_url: &str, job_output_dir: &Path) -> Option<String> {
    let pointer = job_output_dir.join(PENDING_UID);
    let uid = fs::read_to_string(&pointer).ok()?.trim().to_string();
    // Probe with a short timeout: this runs before the poll loop's progress
    // writes, so a hung server must not hold the job's lease open for the
    // client-wide 30 minutes.
    let alive = !uid.is_empty()
        && client
            .get(format!("{base_url}/status/{uid}"))
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .and_then(|response| response.error_for_status())
            .and_then(|response| response.json::<serde_json::Value>())
            .ok()
            .and_then(|value| value["status"].as_str().map(str::to_string))
            .is_some_and(|status| {
                matches!(status.as_str(), "pending" | "processing" | "completed")
            });
    if alive {
        Some(uid)
    } else {
        let _ = fs::remove_file(&pointer);
        None
    }
}

/// Submit the generation, or resume the one a previous attempt submitted.
fn start_or_resume(
    client: &Client,
    base_url: &str,
    payload: &HunyuanJobPayload,
    job_output_dir: &Path,
    input_path: Option<PathBuf>,
    allow_fresh_submission: bool,
) -> Result<String, HunyuanError> {
    if let Some(uid) = live_server_job(client, base_url, job_output_dir) {
        eprintln!("[hunyuan] resuming server job {uid}");
        return Ok(uid);
    }
    // Nothing left to resume and no staged mesh to adopt (the caller already
    // tried): submitting here would buy a second inference for one request.
    if !allow_fresh_submission {
        let previous = fs::read_to_string(job_output_dir.join(ATTEMPT_MARKER))
            .unwrap_or_default()
            .trim()
            .to_string();
        return Err(HunyuanError::InvalidRequest(format!(
            "a previous attempt of this job already submitted a Hunyuan3D generation ({}); 
             this job cannot start another one — {} per request, so retry by starting a new generation",
            if previous.is_empty() {
                "server job no longer held".to_string()
            } else {
                format!("marker: {previous}")
            },
            ONE_ATTEMPT_POLICY
        )));
    }
    let mut request_json = serde_json::json!({
        "text": payload.request.prompt,
    });
    // Hunyuan3DPaintPipeline projects the concept image onto the mesh when
    // texture generation is enabled server-side (--enable_tex) and requested
    // here. Falls back to painted output; explicit false = geometry-only.
    if payload.request.generate_texture != Some(false) {
        request_json["texture"] = serde_json::Value::Bool(true);
    }
    if let Some(seed) = payload.request.seed {
        request_json["seed"] = serde_json::Value::Number(seed.into());
    }
    // Quality presets flow straight into the server's shape pipeline. Without
    // them the server falls back to 128 octree / 5 steps, which is the root
    // cause of unusable blobby geometry.
    let (octree_resolution, num_inference_steps, guidance_scale, face_count) =
        quality_params(&payload.request.quality);
    request_json["octree_resolution"] = serde_json::json!(octree_resolution);
    request_json["num_inference_steps"] = serde_json::json!(num_inference_steps);
    request_json["guidance_scale"] = serde_json::json!(guidance_scale);
    request_json["face_count"] = serde_json::json!(face_count);

    if let Some(path) = input_path {
        let image_bytes = fs::read(&path)?;
        // Normalize before sending: Hunyuan3D reconstructs whatever it is given,
        // so scene details (streets, grass, neon haze) become garbage geometry.
        // Isolate the subject onto a clean white square; on any failure the
        // original bytes flow through unchanged.
        let normalized = crate::source_normalization::normalize_source_image(&image_bytes);
        let b64 = BASE64_STANDARD.encode(&normalized);
        request_json["image"] = serde_json::Value::String(b64);
    }

    let response = client
        .post(format!("{base_url}/send"))
        .json(&request_json)
        .send()?;

    if !response.status().is_success() {
        return Err(HunyuanError::Unavailable(format!(
            "Hunyuan API error: {}",
            response.status()
        )));
    }

    let response_json: serde_json::Value = response.json()?;
    let uid = response_json["uid"]
        .as_str()
        .ok_or_else(|| HunyuanError::InvalidRequest("No UID in response".into()))?
        .to_string();
    // Remember the server job before polling it: a crash during the next hour
    // must find it again instead of paying for a second generation.
    let pointer = job_output_dir.join(PENDING_UID);
    let temporary = job_output_dir.join("pending.json.tmp");
    fs::write(&temporary, &uid)?;
    fs::rename(&temporary, &pointer)?;
    // Written after the pointer: a marker without a uid is still enough to stop
    // a silent second submission, which is the failure it exists to prevent.
    write_attempt_marker(job_output_dir, &uid)?;
    Ok(uid)
}

/// Persist that this job has spent its one inference.
fn write_attempt_marker(job_output_dir: &Path, uid: &str) -> Result<(), HunyuanError> {
    let marker = serde_json::json!({
        "uid": uid,
        "submittedAtMs": now_ms(),
        "providerId": "local.hunyuan",
        "modelIdentifier": HUNYUAN_MODEL_IDENTIFIER,
    })
    .to_string();
    let temporary = job_output_dir.join("attempt.json.tmp");
    fs::write(&temporary, marker)?;
    fs::rename(&temporary, job_output_dir.join(ATTEMPT_MARKER))?;
    Ok(())
}

#[derive(Debug, Error)]
pub enum HunyuanError {
    #[error("invalid hunyuan request: {0}")]
    InvalidRequest(String),
    #[error("hunyuan generation unavailable: {0}")]
    Unavailable(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("base64 decode error: {0}")]
    Base64Decode(#[from] base64::DecodeError),
    #[error(transparent)]
    Validation(#[from] crate::model3d_validation::ModelValidationError),
    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use tempfile::tempdir;

    fn request(source_asset_id: Option<String>) -> HunyuanGenerationRequest {
        HunyuanGenerationRequest {
            schema_version: 1,
            mode: if source_asset_id.is_some() {
                HunyuanMode::ImageTo3d
            } else {
                HunyuanMode::TextTo3d
            },
            prompt: " model ".into(),
            negative_prompt: None,
            source_asset_id,
            profile: HUNYUAN_PROFILE_ID.into(),
            quality: "standard".into(),
            seed: None,
            output_format: "glb".into(),
            generate_texture: None,
        }
    }

    /// One request buys one generation. A later attempt of the same job may
    /// resume a live server uid or adopt a staged mesh, but it must never submit
    /// a fresh `/send` on its own.
    #[test]
    fn a_second_attempt_never_submits_another_generation() {
        let dir = tempdir().unwrap();
        let project = ProjectState::create(&dir.path().join("project"), "Models").unwrap();
        let job_id = Uuid::now_v7().to_string();
        let payload = HunyuanJobPayload {
            provider_id: "local.hunyuan".into(),
            provider_version: "1.0.0".into(),
            model_identifier: Some(HUNYUAN_MODEL_IDENTIFIER.into()),
            request: request(None).normalize().unwrap(),
        };
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts,attempt_count,owner_token) VALUES (?1,'hunyuan.generate','running',?2,1,1,1,1,2,'worker')",
                    rusqlite::params![&job_id, &serde_json::to_string(&payload).unwrap()],
                )
                .map(|_| ())
            })
            .unwrap();
        let error = run_hunyuan_generation(&project, &job_id, "worker", &payload).unwrap_err();
        assert!(
            error.to_string().contains(ONE_ATTEMPT_POLICY),
            "expected the one-attempt refusal, got: {error}"
        );
        let models = project
            .with_db(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM assets WHERE media_kind='model3d'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
            })
            .unwrap();
        assert_eq!(models, 0, "a refused attempt must not mint an asset");
    }

    /// The retry action cannot become a second GPU run: with the attempt budget
    /// spent, only a fresh job is honest.
    #[test]
    fn retry_is_refused_once_the_single_attempt_is_spent() {
        let dir = tempdir().unwrap();
        let project = ProjectState::create(&dir.path().join("project"), "Models").unwrap();
        let job_id = Uuid::now_v7().to_string();
        let payload = HunyuanJobPayload {
            provider_id: "local.hunyuan".into(),
            provider_version: "1.0.0".into(),
            model_identifier: Some(HUNYUAN_MODEL_IDENTIFIER.into()),
            request: request(None).normalize().unwrap(),
        };
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts,attempt_count,retryable,error_code,error_message) VALUES (?1,'hunyuan.generate','failed',?2,1,1,1,1,1,1,'HUNYUAN_UNAVAILABLE','server went away')",
                    rusqlite::params![&job_id, &serde_json::to_string(&payload).unwrap()],
                )
                .map(|_| ())
            })
            .unwrap();
        let error = crate::jobs::retry(&project, &job_id).unwrap_err();
        assert!(
            matches!(
                error,
                crate::jobs::JobError::HunyuanAttemptsExhausted { .. }
            ),
            "unexpected retry outcome: {error}"
        );
    }

    #[test]
    fn staged_mesh_is_adopted_without_calling_the_gpu() {
        let dir = tempdir().unwrap();
        let project = ProjectState::create(&dir.path().join("project"), "Models").unwrap();
        let job_id = Uuid::now_v7().to_string();
        let payload = HunyuanJobPayload {
            provider_id: "local.hunyuan".into(),
            provider_version: "1.0.0".into(),
            model_identifier: Some(HUNYUAN_MODEL_IDENTIFIER.into()),
            request: request(None).normalize().unwrap(),
        };
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts,owner_token) VALUES (?1,'hunyuan.generate','running',?2,1,1,1,2,'worker')",
                    rusqlite::params![&job_id, &serde_json::to_string(&payload).unwrap()],
                )
                .map(|_| ())
            })
            .unwrap();
        let staging = project
            .root
            .join(".nexora")
            .join("jobs")
            .join(&job_id)
            .join("hunyuan_generation");
        fs::create_dir_all(&staging).unwrap();
        fs::write(
            staging.join(STAGED_MODEL),
            crate::model3d_generation::fixture_output(),
        )
        .unwrap();

        // No server runs during tests, so reaching the Hunyuan API would fail:
        // completing proves the staged mesh was adopted, not regenerated.
        let result = run_hunyuan_generation(&project, &job_id, "worker", &payload).unwrap();
        assert_eq!(result.status, "completed");
        assert_eq!(result.asset_ids.len(), 1);
        assert_eq!(
            project
                .with_db(|db| db.query_row(
                    "SELECT status FROM jobs WHERE job_id=?1",
                    [&job_id],
                    |row| row.get::<_, String>(0)
                ))
                .unwrap(),
            // The generation commits the asset; completing the row is the
            // worker's transition, so a crash between the two never costs a
            // second generation.
            "running"
        );
        let master = project
            .root
            .join("assets")
            .join("masters")
            .join(format!("{}.glb", result.asset_ids[0]));
        assert!(master.exists());
        assert!(!staging.join(STAGED_MODEL).exists());

        // Provenance is the audit trail, so it must name the provider that ran,
        // the model declared for the run, and the exact shape parameters the
        // server was asked for — not the profile string in the model column.
        let (parent, provider, version, model, settings): (
            Option<String>,
            String,
            String,
            Option<String>,
            String,
        ) = project
            .with_db(|db| {
                db.query_row(
                    "SELECT parent_asset_id, provider_id, provider_version, model_identifier, generation_settings_json FROM asset_provenance WHERE asset_id=?1",
                    [&result.asset_ids[0]],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
                )
            })
            .unwrap();
        assert_eq!(parent, None, "text_to_3d has no source image to point at");
        assert_eq!(provider, "local.hunyuan");
        assert_eq!(version, "1.0.0");
        assert_eq!(model.as_deref(), Some(HUNYUAN_MODEL_IDENTIFIER));
        let settings: serde_json::Value = serde_json::from_str(&settings).unwrap();
        assert_eq!(settings["quality"], "standard");
        assert_eq!(settings["profile"], HUNYUAN_PROFILE_ID);
        assert_eq!(settings["octreeResolution"], 192);
        assert_eq!(settings["numInferenceSteps"], 10);
        assert_eq!(settings["faceCount"], 40000);
        assert_eq!(settings["modelIdentifier"], HUNYUAN_MODEL_IDENTIFIER);

        // Re-running the same job (a manual retry, a double scan) adopts the
        // committed asset instead of minting a second one.
        let again = run_hunyuan_generation(&project, &job_id, "worker", &payload).unwrap();
        assert_eq!(again.asset_ids, result.asset_ids);
    }

    #[test]
    fn contracts_are_strict_and_capability_values_are_exact() {
        assert_eq!(request(None).normalize().unwrap().prompt, "model");
        let mut value = serde_json::to_value(request(None)).unwrap();
        value["endpoint"] = serde_json::json!("http://example");
        assert!(serde_json::from_value::<HunyuanGenerationRequest>(value).is_err());
        assert!(
            request(Some(Uuid::now_v7().to_string()))
                .normalize()
                .is_ok()
        );
        assert_eq!(
            serde_json::to_string(&crate::providers::Capability::HunyuanTextTo3d).unwrap(),
            "\"hunyuan.text_to_3d\""
        );
        assert_eq!(
            serde_json::to_string(&crate::providers::Capability::HunyuanImageTo3d).unwrap(),
            "\"hunyuan.image_to_3d\""
        );
    }

    #[test]
    fn quality_presets_map_to_aaa_grade_server_params() {
        assert_eq!(quality_params("draft"), (128, 5, 5.0, 30_000));
        assert_eq!(quality_params("standard"), (192, 10, 5.0, 40_000));
        assert_eq!(quality_params("high"), (256, 20, 5.5, 50_000));
        // Unknown values fall back to the safe standard preset.
        assert_eq!(quality_params("ultra"), (192, 10, 5.0, 40_000));

        for quality in ["draft", "standard", "high"] {
            let mut value = request(None);
            value.quality = quality.into();
            assert!(value.normalize().is_ok(), "{quality} must be accepted");
        }
        let mut value = request(None);
        value.quality = "ultra".into();
        assert!(value.normalize().is_err());
    }

    #[test]
    fn image_source_is_managed_intact_decodable_and_read_only() {
        let dir = tempdir().unwrap();
        let project = ProjectState::create(&dir.path().join("project"), "Models").unwrap();
        let id = Uuid::now_v7().to_string();
        let masters = project.root.join("assets").join("masters");
        fs::create_dir_all(&masters).unwrap();
        let path = masters.join(format!("{id}.png"));
        let mut cursor = Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 2)
            .write_to(&mut cursor, image::ImageFormat::Png)
            .unwrap();
        let bytes = cursor.into_inner();
        fs::write(&path, &bytes).unwrap();
        let checksum = format!("{:x}", Sha256::digest(&bytes));
        project.with_db(|db| db.execute("INSERT INTO assets (asset_id,project_id,original_filename,managed_master_path,file_size,checksum,imported_at_ms,status,media_kind) VALUES (?1,?2,'source.png',?3,?4,?5,1,'ready','image')", rusqlite::params![id, project.manifest.project_id, path.to_string_lossy(), bytes.len(), checksum]).map(|_| ())).unwrap();
        let source = resolve_source(&project, &request(Some(id.clone())).normalize().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(source._bytes, bytes);
        assert_eq!(fs::read(&path).unwrap(), bytes);
        fs::write(&path, b"tampered").unwrap();
        assert!(resolve_source(&project, &request(Some(id)).normalize().unwrap()).is_err());
        assert!(
            resolve_source(
                &project,
                &request(Some(Uuid::now_v7().to_string()))
                    .normalize()
                    .unwrap()
            )
            .is_err()
        );
    }

    /// Gate A is enforced at the backend, not by the UI: a generated image only
    /// reaches 3D through an approved review record. Pending and rejected images
    /// are refused even when every other eligibility check would pass.
    #[test]
    fn generated_image_needs_approval_before_handoff() {
        let dir = tempdir().unwrap();
        let project = ProjectState::create(&dir.path().join("project"), "Models").unwrap();
        let masters = project.root.join("assets").join("masters");
        fs::create_dir_all(&masters).unwrap();
        let mut cursor = Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(4, 4)
            .write_to(&mut cursor, image::ImageFormat::Png)
            .unwrap();
        let bytes = cursor.into_inner();
        let checksum = format!("{:x}", Sha256::digest(&bytes));

        let mut ids = Vec::new();
        for name in ["pending", "rejected", "approved"] {
            let id = Uuid::now_v7().to_string();
            let path = masters.join(format!("{id}.png"));
            fs::write(&path, &bytes).unwrap();
            project
                .with_db(|db| {
                    db.execute(
                        "INSERT INTO assets (asset_id,project_id,original_filename,managed_master_path,file_size,checksum,imported_at_ms,status,media_kind,source_type) VALUES (?1,?2,?3,?4,?5,?6,1,'ready','image','generated')",
                        rusqlite::params![id, project.manifest.project_id, format!("{name}.png"), path.to_string_lossy(), bytes.len(), checksum],
                    )
                    .map(|_| ())
                })
                .unwrap();
            if name != "approved" {
                project
                    .with_db(|db| {
                        db.execute(
                            "INSERT INTO asset_approvals (asset_id,status,created_at_ms,updated_at_ms) VALUES (?1,?2,1,1)",
                            rusqlite::params![id, name],
                        )
                        .map(|_| ())
                    })
                    .unwrap();
            } else {
                crate::jobs::approve_image_asset(&project, &id, None).unwrap();
            }
            ids.push(id);
        }

        for (index, label) in ["pending", "rejected"].iter().enumerate() {
            let error = resolve_source(
                &project,
                &request(Some(ids[index].clone())).normalize().unwrap(),
            )
            .expect_err("an unapproved image must not reach 3D");
            assert!(
                error.to_string().contains("sourceAssetId"),
                "{label} refusal should name the gate: {error}"
            );
        }
        assert!(
            resolve_source(
                &project,
                &request(Some(ids[2].clone())).normalize().unwrap()
            )
            .is_ok(),
            "an approved image with valid master must be eligible"
        );
        assert!(
            resolve_source(
                &project,
                &request(Some(Uuid::now_v7().to_string()))
                    .normalize()
                    .unwrap()
            )
            .is_err(),
            "a missing asset must be refused"
        );
    }

    #[test]
    fn oversized_source_dimensions_are_rejected_before_full_decode() {
        let dir = tempdir().unwrap();
        let project = ProjectState::create(&dir.path().join("project"), "Models").unwrap();
        let id = Uuid::now_v7().to_string();
        let masters = project.root.join("assets").join("masters");
        fs::create_dir_all(&masters).unwrap();
        let path = masters.join(format!("{id}.jpg"));
        let bytes = vec![
            0xff, 0xd8, 0xff, 0xc0, 0x00, 0x11, 0x08, 0xff, 0xff, 0xff, 0xff, 0x03, 0x01, 0x11,
            0x00, 0x02, 0x11, 0x00, 0x03, 0x11, 0x00, 0xff, 0xd9,
        ];
        fs::write(&path, &bytes).unwrap();
        let checksum = format!("{:x}", Sha256::digest(&bytes));
        project.with_db(|db| db.execute("INSERT INTO assets (asset_id,project_id,original_filename,managed_master_path,file_size,checksum,imported_at_ms,status,media_kind) VALUES (?1,?2,'huge.jpg',?3,?4,?5,1,'ready','image')", rusqlite::params![id, project.manifest.project_id, path.to_string_lossy(), bytes.len(), checksum]).map(|_| ())).unwrap();
        let error = resolve_source(&project, &request(Some(id)).normalize().unwrap()).unwrap_err();
        assert!(
            error.to_string().contains("megapixel") || error.to_string().contains("dimensions")
        );
    }

    // ---- uid resume over a loopback mock ----------------------------------
    // Contract: a worker that dies mid-generation leaves `pending.json` naming
    // the server job, and Hunyuan3D keeps rendering without us. The retry must
    // finish from that job whenever the server still knows it, and only pay for
    // a new generation when the server forgot it (404) or it failed.

    /// A running job row plus the staging directory an interrupted attempt
    /// leaves: `pending.json` naming the uid the server accepted.
    fn resumable_job(
        root: &Path,
        server_uid: &str,
    ) -> (ProjectState, String, HunyuanJobPayload, PathBuf) {
        let project = ProjectState::create(&root.join("project"), "Models").unwrap();
        let job_id = Uuid::now_v7().to_string();
        let payload = HunyuanJobPayload {
            provider_id: "local.hunyuan".into(),
            provider_version: "1.0.0".into(),
            model_identifier: Some(HUNYUAN_MODEL_IDENTIFIER.into()),
            request: request(None).normalize().unwrap(),
        };
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts,owner_token) VALUES (?1,'hunyuan.generate','running',?2,1,1,1,2,'worker')",
                    rusqlite::params![&job_id, &serde_json::to_string(&payload).unwrap()],
                )
                .map(|_| ())
            })
            .unwrap();
        let staging = project
            .root
            .join(".nexora")
            .join("jobs")
            .join(&job_id)
            .join("hunyuan_generation");
        fs::create_dir_all(&staging).unwrap();
        fs::write(staging.join(PENDING_UID), server_uid).unwrap();
        (project, job_id, payload, staging)
    }

    fn loopback_client() -> Client {
        Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .unwrap()
    }

    /// Every status a live server job can be in is worth resuming. Choosing a
    /// new generation here would throw away a running 45-minute render.
    #[test]
    fn every_live_server_status_is_resumed_without_a_new_send() {
        for status in ["pending", "processing", "completed"] {
            let dir = tempdir().unwrap();
            let (_project, _job_id, payload, staging) = resumable_job(dir.path(), "server-uid-1");
            let server = test_support::MockHttpServer::serve_with(1, move |_, request| {
                assert_eq!(request.request_line(), "GET /status/server-uid-1 HTTP/1.1");
                test_support::json_response(200, "OK", &format!(r#"{{"status":"{status}"}}"#))
            });
            let uid = start_or_resume(
                &loopback_client(),
                server.base_url(),
                &payload,
                &staging,
                None,
                true,
            )
            .unwrap();
            assert_eq!(uid, "server-uid-1", "a {status} server job must be resumed");
            assert_eq!(
                fs::read_to_string(staging.join(PENDING_UID)).unwrap(),
                "server-uid-1",
                "a resumed uid must stay on disk for the next interruption"
            );
            // Joining propagates the handler's request-line assertion, and the
            // mock serves exactly one exchange, so a stray /send fails here too.
            server.join();
        }
    }

    /// The whole point of `pending.json`: poll the surviving uid to completion
    /// and commit the mesh the server produced, without a second generation.
    #[test]
    fn a_resumed_uid_is_polled_to_completion_from_the_server_job() {
        let dir = tempdir().unwrap();
        let (project, job_id, payload, staging) = resumable_job(dir.path(), "server-uid-2");
        let expected = crate::model3d_generation::fixture_output();
        let model = BASE64_STANDARD.encode(&expected);
        let server = test_support::MockHttpServer::serve_with(2, move |index, request| {
            assert_eq!(
                request.request_line(),
                "GET /status/server-uid-2 HTTP/1.1",
                "the resumed job must be polled, never resubmitted"
            );
            if index == 0 {
                // The liveness probe: still rendering, so resume it.
                test_support::ok_response(br#"{"status":"processing"}"#)
            } else {
                test_support::ok_response(
                    format!(r#"{{"status":"completed","model_base64":"{model}"}}"#).as_bytes(),
                )
            }
        });
        let _endpoint = TestEndpoint::at(server.base_url());
        let result = run_hunyuan_generation(&project, &job_id, "worker", &payload);
        let result = result.unwrap();

        assert_eq!(result.status, "completed");
        assert_eq!(result.asset_ids.len(), 1);
        assert_eq!(
            project
                .with_db(|db| db.query_row(
                    "SELECT status FROM jobs WHERE job_id=?1",
                    [&job_id],
                    |row| row.get::<_, String>(0)
                ))
                .unwrap(),
            // The generation commits the asset; completing the row is the
            // worker's transition, so a crash between the two never costs a
            // second generation.
            "running"
        );
        // The committed master is the server's mesh, byte for byte.
        let master = project
            .root
            .join("assets")
            .join("masters")
            .join(format!("{}.glb", result.asset_ids[0]));
        assert_eq!(fs::read(&master).unwrap(), expected);
        assert!(
            !staging.join(PENDING_UID).exists(),
            "a finished generation must drop its server pointer"
        );
        server.join();
    }

    /// A uid the server has forgotten (404) or reports as failed cannot be
    /// resumed; the retry starts a fresh generation and remembers the new uid.
    #[test]
    fn an_unknown_or_failed_uid_falls_through_to_a_fresh_send() {
        for (label, probe) in [
            (
                "unknown",
                test_support::json_response(404, "Not Found", r#"{"error":"no such job"}"#),
            ),
            (
                "failed",
                test_support::json_response(200, "OK", r#"{"status":"failed","error":"cuda oom"}"#),
            ),
        ] {
            let dir = tempdir().unwrap();
            let staging = dir.path().join("staging");
            fs::create_dir_all(&staging).unwrap();
            fs::write(staging.join(PENDING_UID), "dead-uid").unwrap();
            let payload = HunyuanJobPayload {
                provider_id: "local.hunyuan".into(),
                provider_version: "1.0.0".into(),
                model_identifier: Some(HUNYUAN_MODEL_IDENTIFIER.into()),
                request: request(None).normalize().unwrap(),
            };
            let server = test_support::MockHttpServer::serve_with(2, move |index, request| {
                if index == 0 {
                    assert_eq!(request.request_line(), "GET /status/dead-uid HTTP/1.1");
                    probe.clone()
                } else {
                    assert_eq!(request.request_line(), "POST /send HTTP/1.1");
                    test_support::json_response(200, "OK", r#"{"uid":"fresh-uid"}"#)
                }
            });
            let uid = start_or_resume(
                &loopback_client(),
                server.base_url(),
                &payload,
                &staging,
                None,
                true,
            )
            .unwrap();
            assert_eq!(uid, "fresh-uid", "a {label} uid must not be resumed");
            assert_eq!(
                fs::read_to_string(staging.join(PENDING_UID)).unwrap(),
                "fresh-uid",
                "the fresh uid must replace the dead one on disk"
            );
            // The handler already pins request 0 to the dead uid's probe and
            // request 1 to /send; joining surfaces those assertions.
            server.join();
        }
    }

    /// Two attempts of one job reach commit time — a stale worker whose lease
    /// expired while `/send` hung, and the retry autopilot started meanwhile.
    /// Only one may mint a master; the other adopts it instead of doubling the
    /// asset.
    #[test]
    fn a_second_commit_adopts_the_first_asset_instead_of_minting_another() {
        let dir = tempdir().unwrap();
        let (project, job_id, payload, staging) = resumable_job(dir.path(), "server-uid-4");
        let expected = crate::model3d_generation::fixture_output();
        let first =
            commit_generated_model(&project, &job_id, &payload, &expected, &staging).unwrap();

        // The losing attempt brings different bytes; they must not become a
        // second master, and must not overwrite the winner's.
        let second =
            commit_generated_model(&project, &job_id, &payload, b"stale attempt", &staging)
                .unwrap();
        assert_eq!(
            first, second,
            "the second commit must adopt the first asset"
        );

        let (masters, provenance): (i64, i64) = project
            .with_db(|db| {
                Ok::<_, rusqlite::Error>((
                    db.query_row(
                        "SELECT COUNT(*) FROM assets WHERE asset_id=?1",
                        [&first],
                        |row| row.get(0),
                    )?,
                    db.query_row(
                        "SELECT COUNT(*) FROM asset_provenance WHERE generating_job_id=?1",
                        [&job_id],
                        |row| row.get(0),
                    )?,
                ))
            })
            .unwrap();
        assert_eq!(masters, 1);
        assert_eq!(
            provenance, 1,
            "one generation must record one provenance row"
        );
        let master = project
            .root
            .join("assets")
            .join("masters")
            .join(format!("{first}.glb"));
        assert_eq!(fs::read(&master).unwrap(), expected);
        assert!(
            !staging.join(STAGED_MODEL).exists(),
            "a committed generation must not leave staged bytes behind"
        );
    }

    /// End to end through the worker: a resumed generation commits its asset and
    /// the worker reports the row done. The generation must not complete the row
    /// itself — the worker's transition is guarded on `status='running'`, so a
    /// double completion would surface as a tick error after every success.
    #[test]
    fn the_worker_completes_a_resumed_generation_exactly_once() {
        let dir = tempdir().unwrap();
        let (project, job_id, _payload, staging) = resumable_job(dir.path(), "server-uid-5");
        // What recovery leaves behind: the interrupted job queued for its retry.
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET status='queued', owner_token=NULL, attempt_count=0 WHERE job_id=?1",
                    [&job_id],
                )
                .map(|_| ())
            })
            .unwrap();
        let model = BASE64_STANDARD.encode(crate::model3d_generation::fixture_output());
        let server = test_support::MockHttpServer::serve_with(2, move |index, request| {
            assert_eq!(
                request.request_line(),
                "GET /status/server-uid-5 HTTP/1.1",
                "the queued retry must resume the surviving server job"
            );
            if index == 0 {
                test_support::ok_response(br#"{"status":"processing"}"#)
            } else {
                test_support::ok_response(
                    format!(r#"{{"status":"completed","model_base64":"{model}"}}"#).as_bytes(),
                )
            }
        });
        let _endpoint = TestEndpoint::at(server.base_url());
        let ran = crate::jobs::tick(&project, "worker");
        assert!(
            ran.expect("the worker must not error after a successful generation"),
            "the queued job must be claimed and run"
        );

        let (status, completions, assets): (String, i64, i64) =
            project
                .with_db(|db| {
                    Ok::<_, rusqlite::Error>((
                    db.query_row("SELECT status FROM jobs WHERE job_id=?1", [&job_id], |row| {
                        row.get(0)
                    })?,
                    db.query_row(
                        "SELECT COUNT(*) FROM job_events WHERE job_id=?1 AND to_status='completed'",
                        [&job_id],
                        |row| row.get(0),
                    )?,
                    db.query_row(
                        "SELECT COUNT(*) FROM asset_provenance WHERE generating_job_id=?1",
                        [&job_id],
                        |row| row.get(0),
                    )?,
                ))
                })
                .unwrap();
        assert_eq!(status, "completed");
        assert_eq!(completions, 1, "the row may be reported completed once");
        assert_eq!(assets, 1, "one generation makes one master");
        assert!(!staging.join(PENDING_UID).exists());
        server.join();
    }
    /// Queue `job_id` for a retry, the state recovery leaves behind.
    fn queue_for_retry(project: &ProjectState, job_id: &str) {
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET status='queued', owner_token=NULL, attempt_count=0 WHERE job_id=?1",
                    [job_id],
                )
                .map(|_| ())
            })
            .unwrap();
    }

    /// Run `worker` on its own thread and report whether the job's lease was
    /// renewed *late* — after `late_after` — while the body was silent. The only
    /// other writes in that window are dispatch's own progress stamp at t≈0, so
    /// a renewal this late can only be the keeper.
    fn renewed_while_silent(
        project: &ProjectState,
        job_id: &str,
        late_after: std::time::Duration,
        worker: impl FnOnce() -> Result<bool, crate::jobs::JobError> + Send,
    ) -> bool {
        use rusqlite::OptionalExtension;
        use std::time::Instant;

        let started = Instant::now();
        std::thread::scope(|scope| {
            let worker = scope.spawn(worker);
            let mut claimed_at: Option<i64> = None;
            let mut renewed_late = false;
            while !worker.is_finished() {
                let row: Option<(String, i64)> = project
                    .with_db(|db| {
                        db.query_row(
                            "SELECT status,updated_at_ms FROM jobs WHERE job_id=?1",
                            [job_id],
                            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
                        )
                        .optional()
                    })
                    .unwrap();
                if let Some((status, updated_at)) = row
                    && status == "running"
                {
                    let claimed = *claimed_at.get_or_insert(updated_at);
                    if updated_at > claimed && started.elapsed() > late_after {
                        renewed_late = true;
                        break;
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            worker.join().unwrap().expect("the worker must not error");
            renewed_late
        })
    }

    /// The keeper only keeps anything alive if the worker actually wraps it
    /// around the body it runs — and nothing else proves that. Every other lease
    /// test calls `with_lease_keepalive_at` itself, so `run_claimed` could drop
    /// the wrapper and they would all stay green while every leg (Blender
    /// processing included) was retired at the TTL.
    #[test]
    fn the_worker_renews_a_silent_waits_lease() {
        use std::time::Duration;

        let dir = tempdir().unwrap();
        let (project, job_id, _payload, staging) = resumable_job(dir.path(), "server-uid-6");
        queue_for_retry(&project, &job_id);
        let model = BASE64_STANDARD.encode(crate::model3d_generation::fixture_output());

        // The first status poll says nothing for longer than the 5 s heartbeat.
        let server = test_support::MockHttpServer::serve_with(2, move |index, _request| {
            if index == 0 {
                std::thread::sleep(Duration::from_millis(5_800));
                test_support::ok_response(br#"{"status":"processing"}"#)
            } else {
                test_support::ok_response(
                    format!(r#"{{"status":"completed","model_base64":"{model}"}}"#).as_bytes(),
                )
            }
        });
        let url = server.base_url().to_string();

        let renewed_late =
            renewed_while_silent(&project, &job_id, Duration::from_millis(4_500), || {
                let _endpoint = TestEndpoint::at(&url);
                crate::jobs::tick(&project, "worker")
            });

        assert!(
            renewed_late,
            "a silent wait must renew its lease through the worker's keeper"
        );
        assert!(
            !staging.join(PENDING_UID).exists(),
            "the resumed generation must still finish normally"
        );
        server.join();
    }

    /// `/send` itself blocks: the server queues the generation and may sit on the
    /// request for a long time before answering with a uid. Nothing in the job
    /// row moves while it does, so without the keeper a live submit would look
    /// like a dead worker and recovery would start a second generation.
    #[test]
    fn the_worker_renews_its_lease_while_the_submit_is_in_flight() {
        use std::time::Duration;

        let dir = tempdir().unwrap();
        let (project, job_id, _payload, staging) = resumable_job(dir.path(), "unused");
        // No `pending.json`: this attempt must submit, not resume.
        fs::remove_file(staging.join(PENDING_UID)).unwrap();
        queue_for_retry(&project, &job_id);
        let model = BASE64_STANDARD.encode(crate::model3d_generation::fixture_output());

        let server = test_support::MockHttpServer::serve_with(2, move |index, request| {
            if index == 0 {
                assert_eq!(
                    request.request_line(),
                    "POST /send HTTP/1.1",
                    "the stalled request must be the submit"
                );
                std::thread::sleep(Duration::from_millis(5_800));
                test_support::ok_response(br#"{"uid":"server-uid-7"}"#)
            } else {
                assert_eq!(request.request_line(), "GET /status/server-uid-7 HTTP/1.1");
                test_support::ok_response(
                    format!(r#"{{"status":"completed","model_base64":"{model}"}}"#).as_bytes(),
                )
            }
        });
        let url = server.base_url().to_string();

        let renewed_late =
            renewed_while_silent(&project, &job_id, Duration::from_millis(4_500), || {
                let _endpoint = TestEndpoint::at(&url);
                crate::jobs::tick(&project, "worker")
            });

        assert!(
            renewed_late,
            "a submit in flight must keep renewing its lease"
        );
        // The submit's uid was followed to completion: the generation committed
        // its mesh and dropped the pointer it wrote when the uid arrived.
        let (status, assets): (String, i64) = project
            .with_db(|db| {
                Ok((
                    db.query_row(
                        "SELECT status FROM jobs WHERE job_id=?1",
                        [&job_id],
                        |row| row.get(0),
                    )?,
                    db.query_row(
                        "SELECT COUNT(*) FROM asset_provenance WHERE generating_job_id=?1",
                        [&job_id],
                        |row| row.get(0),
                    )?,
                ))
            })
            .unwrap();
        // Driven through `tick`, so the worker's own transition reported it —
        // exactly once, and the submitted uid was followed to completion.
        let completions: i64 = project
            .with_db(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM job_events WHERE job_id=?1 AND to_status='completed'",
                    [&job_id],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!((status.as_str(), assets, completions), ("completed", 1, 1));
        assert!(
            !staging.join(PENDING_UID).exists(),
            "a finished generation must drop its server pointer"
        );
        server.join();
    }
}
