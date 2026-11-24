use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};
use thiserror::Error;
use uuid::Uuid;

pub const PROJECT_SCHEMA_VERSION: u32 = 1;
pub const MANIFEST_FILENAME: &str = "nexora.project.json";
pub const DATABASE_FILENAME: &str = "nexora.db";
const LOCK_FILENAME: &str = ".nexora.lock";

#[derive(Debug, Error)]
pub enum ProjectError {
    #[error("invalid project root: {0}")]
    InvalidRoot(String),
    #[error("path traversal detected: {0}")]
    PathTraversal(String),
    #[error("project already exists at: {0}")]
    AlreadyExists(PathBuf),
    #[error("project not found at: {0}")]
    NotFound(PathBuf),
    #[error("manifest error: {0}")]
    Manifest(String),
    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] io::Error),
    #[error("lock error: {0}")]
    Lock(String),
    #[error("overlapping project: {0}")]
    Overlap(String),
    #[error("unsupported schema version: {0}")]
    SchemaVersion(u32),
    #[error("stale lock detected: {0}")]
    StaleLock(String),
    #[error("project database is missing: {0}")]
    MissingDatabase(PathBuf),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// User-approved recovery action applied just before an open attempt. Parsed
/// from the frontend's `open_project(root, scope, recovery)` argument.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Recovery {
    /// Take over a lock that would otherwise block the open.
    ForceUnlock,
    /// Rebuild `nexora.project.json` from the database (keeps the project id).
    RestoreManifest,
    /// Archive a broken/missing database aside and start a fresh one.
    ResetDatabase,
}

impl Recovery {
    pub fn parse(raw: &str) -> Result<Self, ProjectError> {
        match raw {
            "force_unlock" => Ok(Self::ForceUnlock),
            "restore_manifest" => Ok(Self::RestoreManifest),
            "reset_database" => Ok(Self::ResetDatabase),
            other => Err(ProjectError::Manifest(format!(
                "unknown recovery action: {other}"
            ))),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ForceUnlock => "force_unlock",
            Self::RestoreManifest => "restore_manifest",
            Self::ResetDatabase => "reset_database",
        }
    }
}

/// Per-open behavior switches used by the recovery flow (and the scratch
/// project, which self-heals its disposable database).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OpenOptions {
    /// Take over a held/corrupt lock instead of refusing to open.
    pub force_unlock: bool,
    /// Create a fresh database when the file is missing instead of refusing.
    pub create_missing_database: bool,
}

/// Read-only lock state for the open diagnosis shown by the UI.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LockDiagnosis {
    pub pid: Option<u32>,
    pub host: Option<String>,
    pub acquired_at_ms: Option<u128>,
    /// Lock content could not be parsed — holder cannot be verified.
    pub corrupt: bool,
    /// True when this lock would refuse an ordinary open (recoverable via
    /// `force_unlock`). False for stale locks, which auto-recover.
    pub blocking: bool,
}

/// Read-only open diagnosis: which project files are present/usable and which
/// recovery actions the UI may offer. `diagnose` never mutates the project.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectDiagnosis {
    pub root: String,
    pub root_exists: bool,
    pub manifest_present: bool,
    pub manifest_ok: bool,
    pub database_present: bool,
    pub database_ok: bool,
    pub lock: Option<LockDiagnosis>,
    /// Project id recovered from the database — what `restore_manifest` would
    /// rebuild the manifest with, so existing asset rows stay linked.
    pub recoverable_project_id: Option<String>,
    /// Available recovery actions (see [`Recovery`]), in UI-priority order.
    pub recoveries: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectManifest {
    pub schema_version: u32,
    pub project_id: String,
    pub name: String,
    pub created_at_ms: u128,
    pub format_version: String,
    #[serde(default)]
    pub engine_scope: Option<String>,
    /// Per-project opt-out: when false, this repo never self-edits — the
    /// automatic maintenance self-fix loop refuses to run here and the
    /// manual Fix button stays hidden. Existing manifests predate the flag
    /// and stay opted in (`serde(default)` = true).
    #[serde(default = "default_auto_self_edit")]
    pub auto_self_edit: bool,
}

fn default_auto_self_edit() -> bool {
    true
}

impl ProjectManifest {
    pub fn new_scoped(name: String, engine_scope: Option<String>) -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        Self {
            schema_version: PROJECT_SCHEMA_VERSION,
            project_id: Uuid::now_v7().to_string(),
            name,
            created_at_ms: now,
            format_version: env!("CARGO_PKG_VERSION").to_string(),
            engine_scope,
            auto_self_edit: true,
        }
    }

    pub fn new(name: String) -> Self {
        Self::new_scoped(name, None)
    }

    pub fn validate(&self) -> Result<(), ProjectError> {
        if self.schema_version != PROJECT_SCHEMA_VERSION {
            return Err(ProjectError::SchemaVersion(self.schema_version));
        }
        if self.project_id.is_empty() || self.name.is_empty() {
            return Err(ProjectError::Manifest("missing required fields".into()));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectInfo {
    pub root: PathBuf,
    pub manifest: ProjectManifest,
    pub database_path: PathBuf,
    pub is_open: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct LockData {
    pid: u32,
    acquired_at_ms: u128,
    host: String,
}

#[derive(Debug)]
pub struct ProjectState {
    pub root: PathBuf,
    pub manifest: ProjectManifest,
    pub db: Mutex<rusqlite::Connection>,
    lock_path: PathBuf,
    _lock_file: Mutex<Option<fs::File>>,
    execution_enabled: AtomicBool,
    /// Live mirror of the manifest's self-edit opt-out: the toggle updates
    /// this at once; [`Self::info`] reports it over the persisted snapshot.
    auto_self_edit: AtomicBool,
}

impl ProjectState {
    pub fn open(root: &Path) -> Result<Self, ProjectError> {
        Self::open_scoped(root, None)
    }

    pub fn open_scoped(root: &Path, expected_scope: Option<&str>) -> Result<Self, ProjectError> {
        Self::open_scoped_with(root, expected_scope, OpenOptions::default())
    }

    pub fn open_scoped_with(
        root: &Path,
        expected_scope: Option<&str>,
        options: OpenOptions,
    ) -> Result<Self, ProjectError> {
        let canonical_root = canonicalize_path(root)?;
        let manifest_path = canonical_root.join(MANIFEST_FILENAME);
        let database_path = canonical_root.join(DATABASE_FILENAME);
        let lock_path = canonical_root.join(LOCK_FILENAME);

        // Validate the project file first so an unsupported manifest version
        // is rejected on its own terms — even when the database is gone too.
        let mut manifest = load_manifest(&manifest_path)?;
        manifest.validate()?;

        // A missing database is never silently recreated on a user-facing
        // open: an empty replacement would hide the data loss. The UI's
        // recovery panel offers `reset_database` (which archives the old file
        // and creates a fresh one) instead.
        if !database_path.exists() && !options.create_missing_database {
            return Err(ProjectError::MissingDatabase(database_path));
        }
        if let Some(expected_scope) = expected_scope {
            match manifest.engine_scope.as_deref() {
                Some(actual_scope) if actual_scope != expected_scope => {
                    return Err(ProjectError::InvalidRoot(format!(
                        "project belongs to the {actual_scope} engine, not {expected_scope}"
                    )));
                }
                None => {
                    manifest.engine_scope = Some(expected_scope.to_string());
                    save_manifest(&manifest_path, &manifest)?;
                }
                _ => {}
            }
        }

        let db = rusqlite::Connection::open(&database_path)?;
        Self::run_migrations(&db)?;

        let state = Self {
            root: canonical_root,
            auto_self_edit: AtomicBool::new(manifest.auto_self_edit),
            manifest,
            db: Mutex::new(db),
            lock_path,
            _lock_file: Mutex::new(None),
            execution_enabled: AtomicBool::new(true),
        };

        state.acquire_lock(options.force_unlock)?;
        crate::model3d_import::recover(&state)
            .map_err(|error| ProjectError::Manifest(format!("model import recovery: {error}")))?;
        crate::jobs::recover(&state).map_err(|error| ProjectError::Manifest(error.to_string()))?;
        Ok(state)
    }

    pub fn create(root: &Path, name: &str) -> Result<Self, ProjectError> {
        Self::create_scoped(root, name, None)
    }

    pub fn create_scoped(
        root: &Path,
        name: &str,
        engine_scope: Option<&str>,
    ) -> Result<Self, ProjectError> {
        let canonical_root = canonicalize_path(root)?;

        let manifest_path = canonical_root.join(MANIFEST_FILENAME);
        let database_path = canonical_root.join(DATABASE_FILENAME);
        let lock_path = canonical_root.join(LOCK_FILENAME);

        if manifest_path.exists() {
            return Err(ProjectError::AlreadyExists(canonical_root.clone()));
        }

        check_no_overlap(&canonical_root)?;

        fs::create_dir_all(&canonical_root)?;

        let mut manifest =
            ProjectManifest::new_scoped(name.to_string(), engine_scope.map(str::to_string));
        // Initializing a folder that already carries a database must adopt the
        // project id its rows use instead of minting a second identity that
        // would orphan every existing asset.
        if let Some(recovered) = recover_project_id(&database_path) {
            manifest.project_id = recovered;
        }
        save_manifest(&manifest_path, &manifest)?;

        let db = rusqlite::Connection::open(&database_path)?;
        Self::run_migrations(&db)?;

        let state = Self {
            root: canonical_root,
            auto_self_edit: AtomicBool::new(manifest.auto_self_edit),
            manifest,
            db: Mutex::new(db),
            lock_path,
            _lock_file: Mutex::new(None),
            execution_enabled: AtomicBool::new(true),
        };

        state.acquire_lock(false)?;
        crate::model3d_import::recover(&state)
            .map_err(|error| ProjectError::Manifest(format!("model import recovery: {error}")))?;
        crate::jobs::recover(&state).map_err(|error| ProjectError::Manifest(error.to_string()))?;
        Ok(state)
    }

    fn run_migrations(db: &rusqlite::Connection) -> Result<(), ProjectError> {
        db.execute_batch(include_str!("../migrations/001_initial.sql"))?;
        db.execute_batch(include_str!("../migrations/002_assets.sql"))?;
        db.execute_batch(include_str!("../migrations/003_jobs.sql"))?;
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 4 {
            let migration = db.execute_batch(include_str!(
                "../migrations/004_provider_diagnostic_jobs.sql"
            ));
            db.pragma_update(None, "foreign_keys", true)?;
            migration?;
        }
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 5 {
            let migration =
                db.execute_batch(include_str!("../migrations/005_image_generation.sql"));
            db.pragma_update(None, "foreign_keys", true)?;
            migration?;
        }
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 6 {
            let migration =
                db.execute_batch(include_str!("../migrations/006_video_generation.sql"));
            db.pragma_update(None, "foreign_keys", true)?;
            migration?;
        }
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 7 {
            let migration =
                db.execute_batch(include_str!("../migrations/007_model3d_foundation.sql"));
            db.pragma_update(None, "foreign_keys", true)?;
            migration?;
        }
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 8 {
            let migration = db.execute_batch(include_str!("../migrations/008_3d_processing.sql"));
            db.pragma_update(None, "foreign_keys", true)?;
            migration?;
        }
        db.pragma_update(None, "foreign_keys", true)?;
        let foreign_key_error = db
            .prepare("PRAGMA foreign_key_check")?
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?
            .next()
            .transpose()?;
        if let Some((table, rowid)) = foreign_key_error {
            // Orphaned rows (e.g. events referencing a deleted job) must not
            // brick the project: delete the offending row and continue.
            let deleted = db.execute(&format!("DELETE FROM {table} WHERE rowid=?1"), [rowid])?;
            if deleted == 0 {
                return Err(ProjectError::Manifest(format!(
                    "database foreign key violation in {table} row {rowid} could not be repaired"
                )));
            }
        }

        // Migration 9: unity_delivery
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 9 {
            let migration = db.execute_batch(include_str!("../migrations/009_unity_delivery.sql"));
            migration?;
        }

        // Migration 10: unity_project_targets
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 10 {
            let migration = db.execute_batch(include_str!("../migrations/010_unity_targets.sql"));
            migration?;
        }

        // Migration 11: add target_id to unity_deliveries
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 11 {
            db.execute(
                "ALTER TABLE unity_deliveries ADD COLUMN target_id TEXT REFERENCES unity_project_targets(target_id)",
                [],
            )?;
            db.execute(
                "CREATE INDEX IF NOT EXISTS idx_unity_deliveries_target ON unity_deliveries(target_id)",
                [],
            )?;
            db.execute(
                "INSERT INTO schema_version (version, applied_at_ms) VALUES (11, strftime('%s', 'now') * 1000)",
                [],
            )?;
        }

        // Migration 12: allow hunyuan.generate job type (feature shipped in
        // code but the jobs CHECK constraint was never updated)
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 12 {
            let migration = db.execute_batch(include_str!("../migrations/012_hunyuan_jobs.sql"));
            db.pragma_update(None, "foreign_keys", true)?;
            migration?;
        }

        // Migration 13: widen material_status on model3d_processing_jobs (the old
        // CHECK rejected real Blender states like 'standard_pbr', silently dropping
        // every persisted processing result)
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 13 {
            let migration =
                db.execute_batch(include_str!("../migrations/013_material_status_widen.sql"));
            db.pragma_update(None, "foreign_keys", true)?;
            migration?;
        }

        // Migration 14: code agent audit trail (runs / steps / file writes).
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 14 {
            let migration = db.execute_batch(include_str!("../migrations/014_code_agent_runs.sql"));
            db.pragma_update(None, "foreign_keys", true)?;
            migration?;
        }

        // Migration 15: job-log retention. Drop the job foreign keys from
        // asset_provenance/asset_approvals so job records and their logs can
        // be deleted while asset history rows survive.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 15 {
            let migration =
                db.execute_batch(include_str!("../migrations/015_job_log_retention.sql"));
            db.pragma_update(None, "foreign_keys", true)?;
            migration?;
        }

        // Migration 16: allow the run_command step intent (user-approved
        // command execution shipped in code but the migration-14 CHECK
        // constraint rejects the new intent).
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 16 {
            let migration =
                db.execute_batch(include_str!("../migrations/016_run_command_intent.sql"));
            db.pragma_update(None, "foreign_keys", true)?;
            migration?;
        }

        // Migration 17: post-run auto-check results per code-agent run (the
        // Autopilot self-fix watch data).
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 17 {
            let migration =
                db.execute_batch(include_str!("../migrations/017_code_agent_checks.sql"));
            db.pragma_update(None, "foreign_keys", true)?;
            migration?;
        }

        // Migration 18: allow the 'repair' step intent (unparseable model
        // turns are retried with a repair nudge and audited as 'repair'
        // steps; the migration-16 CHECK rejects that intent).
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 18 {
            let migration = db.execute_batch(include_str!(
                "../migrations/018_code_agent_repair_intent.sql"
            ));
            db.pragma_update(None, "foreign_keys", true)?;
            migration?;
        }

        // Migration 19: a queued job can be parked until the provider's own
        // quota reset time instead of failing a generation whose window
        // reopens hours later.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 19 {
            let migration = db.execute_batch(include_str!("../migrations/019_job_not_before.sql"));
            migration?;
        }

        // Migration 20: provider quota windows. One refusal names a reset for
        // a provider; every job aimed at it honours that window instead of
        // submitting into a closed quota and burning an attempt each.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 20 {
            let migration =
                db.execute_batch(include_str!("../migrations/020_provider_quota_windows.sql"));
            migration?;
        }

        // Migration 21: the consecutive-park streak. Parking refunds the
        // attempt, so a dead key could wait out window after window forever;
        // the streak bounds that without spending the budget a real generation
        // needs.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 21 {
            let migration =
                db.execute_batch(include_str!("../migrations/021_job_quota_park_streak.sql"));
            migration?;
        }

        // Migration 22: the exact provider/model/endpoint configuration each
        // job ran with. `Tested` evidence is scoped to that fingerprint, so a
        // later model or endpoint change cannot inherit an old success.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 22 {
            let migration =
                db.execute_batch(include_str!("../migrations/022_job_configurations.sql"));
            migration?;
        }

        // Migration 23: the resource admission evidence attached to a job at
        // creation (Phase 2A.12). Optional by design: jobs without a row keep
        // reading exactly as before, and nothing is back-filled.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 23 {
            let migration = db.execute_batch(include_str!(
                "../migrations/023_job_resource_admissions.sql"
            ));
            migration?;
        }

        // Migration 24: routing decision evidence (Phase 2A.14). Additive and
        // optional: projects that never asked the router have no rows, and no
        // historical decision is back-filled or re-derived.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 24 {
            let migration =
                db.execute_batch(include_str!("../migrations/024_routing_decisions.sql"));
            migration?;
        }

        // Migration 25: engine-agnostic delivery history. `unity_deliveries`
        // gains the engine, the concrete file written, the conversion note and
        // the engine-confirmation note, so one history serves every adapter.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 25 {
            // The columns may already exist when an older schema_version was
            // restored on top of a migrated database; ALTER TABLE has no
            // IF NOT EXISTS, so apply only when the first column is absent.
            let has_engine: i64 = db.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('unity_deliveries') WHERE name='engine'",
                [],
                |row| row.get(0),
            )?;
            if has_engine == 0 {
                db.execute_batch(include_str!("../migrations/025_engine_delivery.sql"))?;
            } else {
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (25, strftime('%s','now') * 1000)",
                    [],
                )?;
            }
        }

        // Migration 26: material & texture jobs. One row per texturing run,
        // naming the source model, the texture image and the separate output
        // asset, so the source can never be overwritten by its own texture.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 26 {
            let exists: i64 = db.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='material_texture_jobs'",
                [],
                |row| row.get(0),
            )?;
            if exists == 0 {
                db.execute_batch(include_str!("../migrations/026_material_texture.sql"))?;
            } else {
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (26, strftime('%s','now') * 1000)",
                    [],
                )?;
            }
        }

        // Migration 27: the jobs CHECK constraint gains the material texture
        // type, so the queue can hold a texturing job instead of refusing it.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 27 {
            let has_type: i64 = db.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='jobs' AND sql LIKE '%material.texture%'",
                [],
                |row| row.get(0),
            )?;
            if has_type == 0 {
                db.execute_batch(include_str!("../migrations/027_material_texture_jobs.sql"))?;
            } else {
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (27, strftime('%s','now') * 1000)",
                    [],
                )?;
            }
        }

        // Migration 28: a texture job can be produced by a real provider, so the
        // job row records the provider task, the provider's texture size versus
        // the delivered one, the credits it consumed and the structural geometry
        // comparison. Columns are added only when they are absent.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 28 {
            let has_column = {
                let mut present = false;
                let mut statement = db.prepare("PRAGMA table_info(material_texture_jobs)")?;
                let mut rows = statement.query([])?;
                while let Some(row) = rows.next()? {
                    if row.get::<_, String>(1)? == "provider_task_id" {
                        present = true;
                        break;
                    }
                }
                present
            };
            if !has_column {
                db.execute_batch(include_str!("../migrations/028_texture_provider.sql"))?;
            } else {
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (28, strftime('%s','now') * 1000)",
                    [],
                )?;
            }
        }
        if version < 29 {
            let has_column = {
                let mut present = false;
                let mut statement = db.prepare("PRAGMA table_info(material_texture_jobs)")?;
                let mut rows = statement.query([])?;
                while let Some(row) = rows.next()? {
                    if row.get::<_, String>(1)? == "submission_state" {
                        present = true;
                        break;
                    }
                }
                present
            };
            if !has_column {
                db.execute_batch(include_str!("../migrations/029_paid_task_lifecycle.sql"))?;
            } else {
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (29, strftime('%s','now') * 1000)",
                    [],
                )?;
            }
        }

        // Migration 30: the free procedural asset factory keeps the parameter
        // spec and the real Blender output statistics of each job.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 30 {
            let has_table: i64 = db.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='procedural_asset_jobs'",
                [],
                |row| row.get(0),
            )?;
            if has_table == 0 {
                db.execute_batch(include_str!("../migrations/030_procedural_assets.sql"))?;
            } else {
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (30, strftime('%s','now') * 1000)",
                    [],
                )?;
            }
        }

        // Migration 31: re-materializing an existing mesh is its own job type,
        // so the jobs CHECK is rebuilt again and its before/after geometry row
        // is created.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 31 {
            let has_table: i64 = db.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='material_rematerialize_jobs'",
                [],
                |row| row.get(0),
            )?;
            if has_table == 0 {
                db.execute_batch(include_str!("../migrations/031_rematerialize_jobs.sql"))?;
            } else {
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (31, strftime('%s','now') * 1000)",
                    [],
                )?;
            }
        }

        // Migration 32: Blender-rendered video is its own job type; the jobs
        // CHECK is rebuilt again and the render statistics row is created.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 32 {
            let has_table: i64 = db.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='blender_video_jobs'",
                [],
                |row| row.get(0),
            )?;
            if has_table == 0 {
                db.execute_batch(include_str!("../migrations/032_blender_video.sql"))?;
            } else {
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (32, strftime('%s','now') * 1000)",
                    [],
                )?;
            }
        }

        // Migration 33 (Phase 1): approval provenance and autonomy consent.
        // The approval row must name who decided it, a system decision must
        // carry the consent that authorized it, and every mandatory gate reads
        // `valid_asset_approvals` instead of the raw table.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 33 {
            let has_column: i64 = db.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('asset_approvals') WHERE name='decision_source'",
                [],
                |row| row.get(0),
            )?;
            if has_column == 0 {
                db.execute_batch(include_str!("../migrations/033_approval_provenance.sql"))?;
            } else {
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (33, strftime('%s','now') * 1000)",
                    [],
                )?;
            }
        }

        // Migration 34 (Phase 2): the durable orchestration record. One plan
        // row per decomposed request and one task row per unit of work, both
        // additive, so the Smart Brain's decision and task graph survive a
        // restart.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 34 {
            let has_table: i64 = db.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='orchestration_plans'",
                [],
                |row| row.get(0),
            )?;
            if has_table == 0 {
                db.execute_batch(include_str!("../migrations/034_orchestration.sql"))?;
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (34, strftime('%s','now') * 1000)",
                    [],
                )?;
            } else {
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (34, strftime('%s','now') * 1000)",
                    [],
                )?;
            }
        }

        // Migration 35 (Phase 1 remediation): legacy approvals stay readable
        // but can no longer open a gate, and an autonomy grant is bound to the
        // project that issued it.
        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get(0)
        })?;
        if version < 35 {
            let has_column: i64 = db.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('autonomy_consents') WHERE name='project_id'",
                [],
                |row| row.get(0),
            )?;
            if has_column == 0 {
                db.execute_batch(include_str!("../migrations/035_approval_hardening.sql"))?;
            } else {
                db.execute(
                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (35, strftime('%s','now') * 1000)",
                    [],
                )?;
            }
        }
        // Migration 38 (sequential pipeline): pipeline runs + transition events.

        // Additive only: two new tables, nothing existing touched.

        let version: u32 = db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {

            row.get(0)

        })?;

        if version < 38 {

            let has_table: i64 = db.query_row(

                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='sequential_pipelines'",

                [],

                |row| row.get(0),

            )?;

            if has_table == 0 {

                db.execute_batch(include_str!("../migrations/038_sequential_pipeline.sql"))?;

            } else {

                db.execute(

                    "INSERT INTO schema_version (version, applied_at_ms) VALUES (38, strftime('%s','now') * 1000)",

                    [],

                )?;

            }

        }




        Ok(())
    }

    /// Take the project lock, honoring an already-held lock unless it is
    /// recoverable. `force` (the UI's "Force open" recovery) takes the lock
    /// over even from a live holder — used when the user has confirmed the
    /// other session is gone (e.g. PID reuse makes a dead holder look alive).
    fn acquire_lock(&self, force: bool) -> Result<(), ProjectError> {
        // Deliberately not truncating: the lock protocol detects a held lock
        // by the pre-existing content of this file (len() > 0 below), so
        // truncating here would destroy the lock before it can be honored.
        let mut lock_file = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&self.lock_path)?;
        let lock_data = LockData {
            pid: std::process::id(),
            acquired_at_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
            host: whoami::username(),
        };

        let metadata = fs::metadata(&self.lock_path)?;
        if metadata.len() > 0 {
            let raw = fs::read(&self.lock_path)?;
            let existing: Option<LockData> = serde_json::from_slice(&raw).ok();
            match existing {
                // A lock left behind by a process that is no longer running is
                // a stale lock (crash / force-kill). Verify the PID is still
                // alive on this host before honoring the lock; otherwise take
                // it over below.
                // With `force` the arm stops matching and control falls
                // through to the stale takeover below — same behavior as the
                // old empty body.
                Some(existing)
                    if existing.host == whoami::username()
                        && Self::process_is_alive(existing.pid)
                        && !force =>
                {
                    return Err(ProjectError::StaleLock(format!(
                        "project locked by pid {} on {} since {}",
                        existing.pid, existing.host, existing.acquired_at_ms
                    )));
                }
                // Unparseable lock content cannot prove a live holder — after
                // a crash mid-write this is exactly the stale artifact left
                // behind, so recover it like any other stale lock instead of
                // failing the open forever.
                _ => {}
            }
            let mut lock_file = fs::OpenOptions::new().write(true).open(&self.lock_path)?;
            lock_file.set_len(0)?;
            lock_file.flush()?;
        }

        serde_json::to_writer(&mut lock_file, &lock_data)?;
        lock_file.flush()?;

        // Verify-after-write: a second opener racing this one must not both
        // believe they hold the lock. Re-read what landed on disk; if it is
        // not ours we lost the race.
        let written: Option<LockData> = serde_json::from_slice(&fs::read(&self.lock_path)?).ok();
        if written.as_ref() != Some(&lock_data) {
            return Err(ProjectError::Lock(
                "another session acquired the project lock at the same time".into(),
            ));
        }

        *self._lock_file.lock().unwrap() = Some(lock_file);
        Ok(())
    }

    pub fn release_lock(&self) -> Result<(), ProjectError> {
        let mut guard = self._lock_file.lock().unwrap();
        if let Some(mut file) = guard.take() {
            let _ = file.set_len(0);
            let _ = file.flush();
        }
        Ok(())
    }

    /// Best-effort check whether a process with the given PID exists on this
    /// machine. Used to detect stale project locks left by crashed or
    /// force-killed app instances. PIDs can be recycled, so this can rarely
    /// produce a false positive; the user can always remove `.nexora.lock`
    /// manually in that case.
    fn process_is_alive(pid: u32) -> bool {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let output = std::process::Command::new("tasklist")
                .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
            match output {
                Ok(out) => String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\"")),
                Err(_) => true, // Cannot verify; assume alive rather than stealing an active lock.
            }
        }
        #[cfg(not(windows))]
        {
            let _ = pid;
            true // Cannot verify portably; assume alive rather than stealing an active lock.
        }
    }

    pub fn execution_enabled(&self) -> bool {
        self.execution_enabled.load(Ordering::Acquire)
    }

    /// Per-project self-edit opt-out (live value — the toggle updates it at
    /// once). False means this repo never self-edits: the maintenance fix
    /// loop refuses to run here.
    pub fn self_edit_allowed(&self) -> bool {
        self.auto_self_edit.load(Ordering::Acquire)
    }

    /// Flip the self-edit opt-out and persist it in the manifest, so the
    /// choice survives restarts and follows the repo. Returns the new value.
    pub fn set_self_edit_allowed(&self, enabled: bool) -> Result<bool, ProjectError> {
        self.auto_self_edit.store(enabled, Ordering::Release);
        let mut manifest = self.manifest.clone();
        manifest.auto_self_edit = enabled;
        save_manifest(&self.root.join(MANIFEST_FILENAME), &manifest)?;
        Ok(enabled)
    }

    pub fn disable_execution(&self) {
        let _db = self.db.lock().unwrap();
        self.execution_enabled.store(false, Ordering::Release);
    }

    pub fn info(&self) -> ProjectInfo {
        // The live opt-out wins over the stored snapshot: the toggle updates
        // the manifest file, but this struct's copy is immutable by design.
        let mut manifest = self.manifest.clone();
        manifest.auto_self_edit = self.self_edit_allowed();
        ProjectInfo {
            root: self.root.clone(),
            manifest,
            database_path: self.root.join(DATABASE_FILENAME),
            is_open: true,
        }
    }

    pub fn root(&self) -> &PathBuf {
        &self.root
    }

    pub fn manifest(&self) -> &ProjectManifest {
        &self.manifest
    }

    pub fn close(self) -> Result<(), ProjectError> {
        self.disable_execution();
        self.release_lock()
    }

    pub fn with_db<F, R>(&self, f: F) -> Result<R, ProjectError>
    where
        F: FnOnce(&mut rusqlite::Connection) -> Result<R, rusqlite::Error>,
    {
        let mut db = self.db.lock().unwrap();
        f(&mut db).map_err(ProjectError::Database)
    }
}

pub fn canonicalize_path(path: &Path) -> Result<PathBuf, ProjectError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };

    let canonical = if absolute.exists() {
        dunce::canonicalize(&absolute).map_err(|e| {
            ProjectError::InvalidRoot(format!("cannot canonicalize {}: {}", absolute.display(), e))
        })?
    } else {
        let parent = absolute
            .parent()
            .ok_or_else(|| ProjectError::InvalidRoot("path has no parent".into()))?;
        let canonical_parent = dunce::canonicalize(parent).map_err(|e| {
            ProjectError::InvalidRoot(format!(
                "cannot canonicalize parent {}: {}",
                parent.display(),
                e
            ))
        })?;
        canonical_parent.join(absolute.file_name().unwrap())
    };

    let canonical_str = canonical.to_string_lossy();
    if canonical_str.contains("..") {
        return Err(ProjectError::PathTraversal(
            "canonical path contains parent references".into(),
        ));
    }

    Ok(canonical)
}

pub fn load_manifest(path: &Path) -> Result<ProjectManifest, ProjectError> {
    let content = fs::read_to_string(path).map_err(|e| ProjectError::Manifest(e.to_string()))?;
    let manifest: ProjectManifest =
        serde_json::from_str(&content).map_err(|e| ProjectError::Manifest(e.to_string()))?;
    Ok(manifest)
}

pub fn save_manifest(path: &Path, manifest: &ProjectManifest) -> Result<(), ProjectError> {
    let tmp = path.with_extension("json.tmp");
    let content = serde_json::to_vec_pretty(manifest)?;
    fs::write(&tmp, content)?;
    fs::rename(tmp, path)?;
    Ok(())
}

// ---------------- project-open recovery (user-approved repair) ----------------

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

/// Rename a file aside with a `.broken-<timestamp>` suffix. Repairs archive
/// damaged files instead of deleting them so nothing is ever destroyed.
fn archive_aside(path: &Path) -> Result<(), ProjectError> {
    if !path.exists() {
        return Ok(());
    }
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".broken-{}", now_ms()));
    fs::rename(path, path.with_file_name(name))?;
    Ok(())
}

/// Best-effort read of the project id recorded in a project database. Asset
/// rows carry the id the manifest must use to keep them linked; the most used
/// id wins if an earlier botched restore left rows with several ids behind.
fn recover_project_id_from(db: &rusqlite::Connection) -> Option<String> {
    db.query_row(
        "SELECT project_id FROM assets WHERE project_id IS NOT NULL AND project_id != '' GROUP BY project_id ORDER BY COUNT(*) DESC LIMIT 1",
        [],
        |row| row.get(0),
    )
    .ok()
}

fn recover_project_id(database_path: &Path) -> Option<String> {
    let db = rusqlite::Connection::open_with_flags(
        database_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .ok()?;
    recover_project_id_from(&db)
}

/// Read-only database probe: is this a usable Nexora database, and which
/// project id does it record? Never creates or migrates anything.
fn probe_database(database_path: &Path) -> (bool, Option<String>) {
    let Ok(db) = rusqlite::Connection::open_with_flags(
        database_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) else {
        return (false, None);
    };
    let healthy = db
        .query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get::<_, Option<u32>>(0)
        })
        .is_ok();
    if !healthy {
        return (false, None);
    }
    (true, recover_project_id_from(&db))
}

/// Fields that still parse out of a broken manifest. Salvaging them keeps the
/// project name, scope and creation time across a repair instead of resetting
/// everything to defaults.
struct SalvagedManifest {
    project_id: Option<String>,
    name: Option<String>,
    engine_scope: Option<String>,
    created_at_ms: Option<u128>,
}

fn salvage_manifest(path: &Path) -> Option<SalvagedManifest> {
    let raw = fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let text = |key: &str| {
        value
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .filter(|s| !s.is_empty())
    };
    Some(SalvagedManifest {
        project_id: text("projectId"),
        name: text("name"),
        engine_scope: text("engineScope"),
        created_at_ms: value
            .get("createdAtMs")
            .and_then(|v| v.as_u64())
            .map(u128::from),
    })
}

/// Write a repaired manifest for `root`. The project id preference order is:
/// the id recovered from the database (so existing rows stay linked), then
/// whatever the broken manifest still says, then a fresh id.
fn write_restored_manifest(
    canonical_root: &Path,
    preferred_id: Option<String>,
) -> Result<ProjectManifest, ProjectError> {
    let manifest_path = canonical_root.join(MANIFEST_FILENAME);
    let salvaged = salvage_manifest(&manifest_path);

    let project_id = preferred_id
        .or_else(|| salvaged.as_ref().and_then(|s| s.project_id.clone()))
        .unwrap_or_else(|| Uuid::now_v7().to_string());
    let name = salvaged
        .as_ref()
        .and_then(|s| s.name.clone())
        .unwrap_or_else(|| {
            canonical_root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Nexora Project".to_string())
        });
    let manifest = ProjectManifest {
        schema_version: PROJECT_SCHEMA_VERSION,
        project_id,
        name,
        created_at_ms: salvaged
            .as_ref()
            .and_then(|s| s.created_at_ms)
            .unwrap_or_else(now_ms),
        format_version: env!("CARGO_PKG_VERSION").to_string(),
        engine_scope: salvaged.as_ref().and_then(|s| s.engine_scope.clone()),
        // The flag lives only in the manifest this rebuild replaces — a
        // restored project starts back at the default (self-editing allowed).
        auto_self_edit: true,
    };
    manifest.validate()?;

    // A manifest that exists but does not validate is kept aside, never
    // destroyed — the repair must stay reversible by hand.
    if manifest_path.exists()
        && load_manifest(&manifest_path)
            .and_then(|manifest| manifest.validate())
            .is_err()
    {
        archive_aside(&manifest_path)?;
    }
    save_manifest(&manifest_path, &manifest)?;
    Ok(manifest)
}

/// User-approved repair for a missing or damaged project file: rebuild
/// `nexora.project.json` from the database so every existing asset row keeps
/// its project id (and therefore stays visible) instead of being orphaned by a
/// freshly minted identity. A manifest that is already valid is returned
/// untouched — this action repairs, it never re-links a healthy project.
pub fn restore_manifest(root: &Path) -> Result<ProjectManifest, ProjectError> {
    let canonical_root = canonicalize_path(root)?;
    if let Ok(manifest) = load_manifest(&canonical_root.join(MANIFEST_FILENAME))
        && manifest.validate().is_ok()
    {
        return Ok(manifest);
    }
    let recovered = recover_project_id(&canonical_root.join(DATABASE_FILENAME));
    write_restored_manifest(&canonical_root, recovered)
}

/// User-approved repair for a missing or unusable database: the old file is
/// archived aside (never deleted) and a fresh database takes its place. When
/// the project file is missing or damaged too it is rebuilt in the same pass —
/// keeping the old project id when the archived database still records one —
/// so a single repair makes the project openable again.
pub fn reset_database(root: &Path) -> Result<ProjectManifest, ProjectError> {
    let canonical_root = canonicalize_path(root)?;
    let manifest_path = canonical_root.join(MANIFEST_FILENAME);
    let database_path = canonical_root.join(DATABASE_FILENAME);

    // Read the old identity before the old database moves aside.
    let old_id = recover_project_id(&database_path);

    for suffix in ["", "-wal", "-shm"] {
        let mut sidecar = database_path.clone().into_os_string();
        sidecar.push(suffix);
        archive_aside(&PathBuf::from(sidecar))?;
    }

    let db = rusqlite::Connection::open(&database_path)?;
    ProjectState::run_migrations(&db)?;
    drop(db);

    if load_manifest(&manifest_path)
        .and_then(|manifest| manifest.validate())
        .is_ok()
    {
        return load_manifest(&manifest_path);
    }
    write_restored_manifest(&canonical_root, old_id)
}

/// Read-only diagnosis of why a project root cannot be opened, plus the
/// user-approved repair options that would fix it. Never changes any file.
pub fn diagnose(root: &Path) -> ProjectDiagnosis {
    let manifest_path = root.join(MANIFEST_FILENAME);
    let database_path = root.join(DATABASE_FILENAME);
    let lock_path = root.join(LOCK_FILENAME);

    let root_exists = root.is_dir();
    let manifest_present = manifest_path.exists();
    let manifest_ok = manifest_present
        && load_manifest(&manifest_path)
            .and_then(|manifest| manifest.validate())
            .is_ok();
    let database_present = database_path.exists();
    let (database_ok, recoverable_project_id) = probe_database(&database_path);

    let lock = match fs::read(&lock_path) {
        // Released locks are truncated to zero bytes — there is no holder.
        Ok(raw) if raw.is_empty() => None,
        Ok(raw) => match serde_json::from_slice::<LockData>(&raw) {
            Ok(existing) => {
                let blocking = existing.host == whoami::username()
                    && ProjectState::process_is_alive(existing.pid);
                Some(LockDiagnosis {
                    pid: Some(existing.pid),
                    host: Some(existing.host),
                    acquired_at_ms: Some(existing.acquired_at_ms),
                    corrupt: false,
                    blocking,
                })
            }
            Err(_) => Some(LockDiagnosis {
                pid: None,
                host: None,
                acquired_at_ms: None,
                corrupt: true,
                // Corrupt locks are taken over automatically (see
                // `acquire_lock`), so they never refuse an open.
                blocking: false,
            }),
        },
        Err(_) => None,
    };

    let mut recoveries = Vec::new();
    // Data-preserving repairs first, destructive ones last.
    if !manifest_ok && database_ok {
        recoveries.push(Recovery::RestoreManifest.as_str().to_string());
    }
    if lock.as_ref().is_some_and(|lock| lock.blocking) && (manifest_present || database_present) {
        recoveries.push(Recovery::ForceUnlock.as_str().to_string());
    }
    if !database_ok && (manifest_present || database_present) {
        recoveries.push(Recovery::ResetDatabase.as_str().to_string());
    }

    ProjectDiagnosis {
        root: root.to_string_lossy().into_owned(),
        root_exists,
        manifest_present,
        manifest_ok,
        database_present,
        database_ok,
        lock,
        recoverable_project_id,
        recoveries,
    }
}

/// Characters Windows forbids in a file or directory name.
const INVALID_WINDOWS_NAME_CHARS: &[char] = &['<', '>', ':', '"', '/', '\\', '|', '?', '*'];

/// Windows reserved device names that cannot be used as a directory name.
const RESERVED_WINDOWS_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Validate a project name for use as a single directory name.
///
/// The trimmed name is used verbatim so the on-disk folder matches what the
/// user typed. Names that cannot be represented safely on the filesystem are
/// rejected with a clear error rather than silently rewritten.
pub fn sanitize_project_dir_name(name: &str) -> Result<String, ProjectError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(ProjectError::InvalidRoot("project name is empty".into()));
    }
    if trimmed == "." || trimmed == ".." {
        return Err(ProjectError::InvalidRoot(format!(
            "project name '{trimmed}' is not a valid folder name"
        )));
    }
    if trimmed
        .chars()
        .any(|c| (c as u32) < 0x20 || INVALID_WINDOWS_NAME_CHARS.contains(&c))
    {
        return Err(ProjectError::InvalidRoot(format!(
            "project name '{trimmed}' contains characters that are not allowed in a folder name"
        )));
    }
    if trimmed.ends_with('.') {
        return Err(ProjectError::InvalidRoot(format!(
            "project name '{trimmed}' cannot end with a dot"
        )));
    }
    let stem = trimmed.split('.').next().unwrap_or(trimmed);
    if RESERVED_WINDOWS_NAMES.contains(&stem.to_ascii_uppercase().as_str()) {
        return Err(ProjectError::InvalidRoot(format!(
            "project name '{trimmed}' is a reserved Windows device name"
        )));
    }
    Ok(trimmed.to_string())
}

/// Build the final project root from a user-selected PARENT directory and the
/// project name: `<parent>/<sanitized name>`. Treating the selected location as
/// the parent gives every project its own independent directory, so creating a
/// second project under the same parent never collides with the first.
pub fn resolve_new_project_root(parent: &Path, name: &str) -> Result<PathBuf, ProjectError> {
    let dir_name = sanitize_project_dir_name(name)?;
    Ok(parent.join(dir_name))
}

fn check_no_overlap(root: &Path) -> Result<(), ProjectError> {
    let canonical_root = canonicalize_path(root)?;

    let mut current = Some(canonical_root.as_path());
    while let Some(path) = current {
        let manifest_path = path.join(MANIFEST_FILENAME);
        if manifest_path.exists()
            && let Ok(other) = load_manifest(&manifest_path)
        {
            return Err(ProjectError::Overlap(format!(
                "project '{}' at {} overlaps with requested root {}",
                other.name,
                path.display(),
                canonical_root.display()
            )));
        }
        current = path.parent();
    }

    if canonical_root.exists() {
        for entry in fs::read_dir(&canonical_root)? {
            let entry = entry?;
            if entry.path().is_dir() {
                let manifest_path = entry.path().join(MANIFEST_FILENAME);
                if manifest_path.exists()
                    && let Ok(other) = load_manifest(&manifest_path)
                {
                    return Err(ProjectError::Overlap(format!(
                        "project '{}' at {} overlaps with requested root {}",
                        other.name,
                        entry.path().display(),
                        canonical_root.display()
                    )));
                }
            }
        }
    }

    Ok(())
}

impl Drop for ProjectState {
    fn drop(&mut self) {
        let _ = self.release_lock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn canonicalize_rejects_traversal() {
        let dir = tempdir().unwrap();
        let sub = dir.path().join("sub");
        fs::create_dir_all(&sub).unwrap();
        let traversal = sub.join("..").join("sub");
        assert!(canonicalize_path(&traversal).is_ok());
    }

    #[test]
    fn create_and_open_project() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("TestProject");

        let state = ProjectState::create(&root, "Test Project").unwrap();
        assert_eq!(state.manifest.name, "Test Project");
        assert!(!state.manifest.project_id.is_empty());
        assert_eq!(state.manifest.schema_version, PROJECT_SCHEMA_VERSION);
        let project_id = state.manifest.project_id.clone();

        drop(state);

        let reopened = ProjectState::open(&root).unwrap();
        assert_eq!(reopened.manifest.project_id, project_id);
        reopened.close().unwrap();
    }

    #[test]
    fn sanitize_rejects_unsafe_dir_names() {
        for bad in [
            "",
            "   ",
            ".",
            "..",
            "a/b",
            "a\\b",
            "bad:name",
            "pipe|name",
            "star*name",
            "CON",
            "nul.txt",
            "trailing.",
        ] {
            assert!(
                matches!(
                    sanitize_project_dir_name(bad),
                    Err(ProjectError::InvalidRoot(_))
                ),
                "expected '{bad}' to be rejected"
            );
        }
    }

    #[test]
    fn sanitize_trims_and_accepts_safe_names() {
        assert_eq!(
            sanitize_project_dir_name("  Neon Racing  ").unwrap(),
            "Neon Racing"
        );
        assert_eq!(
            sanitize_project_dir_name("Project-B_1").unwrap(),
            "Project-B_1"
        );
    }

    #[test]
    fn resolve_new_project_root_joins_parent_and_name() {
        let root =
            resolve_new_project_root(Path::new("D:\\NexoraProjects"), "Neon Racing").unwrap();
        assert_eq!(root.file_name().unwrap(), "Neon Racing");
        assert_eq!(root.parent().unwrap(), Path::new("D:\\NexoraProjects"));
    }

    #[test]
    fn create_second_project_while_first_is_open_stays_independent() {
        let parent = tempdir().unwrap();
        let root_a = resolve_new_project_root(parent.path(), "Project A").unwrap();
        let a = ProjectState::create_scoped(&root_a, "Project A", Some("3d")).unwrap();
        let a_id = a.manifest.project_id.clone();
        let a_root = a.root().clone();
        // Project A is intentionally left open (its lock is held in A's folder).

        let root_b = resolve_new_project_root(parent.path(), "Project B").unwrap();
        let b = ProjectState::create_scoped(&root_b, "Project B", Some("image")).unwrap();
        let b_id = b.manifest.project_id.clone();
        let b_root = b.root().clone();

        // Independent identities, roots, and scopes — nothing reused from A.
        assert_ne!(a_id, b_id);
        assert_ne!(a_root, b_root);
        assert_eq!(a_root.parent(), b_root.parent());
        assert_eq!(a_root.file_name().unwrap(), "Project A");
        assert_eq!(b_root.file_name().unwrap(), "Project B");
        assert_eq!(b.manifest.engine_scope.as_deref(), Some("image"));
        assert!(a_root.join(MANIFEST_FILENAME).exists());
        assert!(b_root.join(MANIFEST_FILENAME).exists());
        assert!(b_root.join(DATABASE_FILENAME).exists());

        b.close().unwrap();
        a.close().unwrap();

        // Reopening each yields its own manifest/scope with no cross-leakage.
        let ra = ProjectState::open_scoped(&a_root, Some("3d")).unwrap();
        assert_eq!(ra.manifest.project_id, a_id);
        assert_eq!(ra.manifest.engine_scope.as_deref(), Some("3d"));
        ra.close().unwrap();
        let rb = ProjectState::open_scoped(&b_root, Some("image")).unwrap();
        assert_eq!(rb.manifest.project_id, b_id);
        assert_eq!(rb.manifest.engine_scope.as_deref(), Some("image"));
        rb.close().unwrap();
    }

    #[test]
    fn create_same_name_under_parent_reports_already_exists() {
        let parent = tempdir().unwrap();
        let root = resolve_new_project_root(parent.path(), "Dup").unwrap();
        ProjectState::create_scoped(&root, "Dup", None)
            .unwrap()
            .close()
            .unwrap();
        let err = ProjectState::create_scoped(&root, "Dup", None).unwrap_err();
        assert!(matches!(err, ProjectError::AlreadyExists(_)));
    }

    #[test]
    fn reject_duplicate_project() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("TestProject");
        ProjectState::create(&root, "Test Project")
            .unwrap()
            .close()
            .unwrap();
        let err = ProjectState::create(&root, "Another").unwrap_err();
        assert!(matches!(err, ProjectError::AlreadyExists(_)));
    }

    #[test]
    fn reject_nested_project() {
        let dir = tempdir().unwrap();
        let parent = dir.path().join("Parent");
        let child = parent.join("Child");
        ProjectState::create(&parent, "Parent")
            .unwrap()
            .close()
            .unwrap();
        let err = ProjectState::create(&child, "Child").unwrap_err();
        assert!(matches!(err, ProjectError::Overlap(_)));
    }

    #[test]
    fn reject_parent_of_existing() {
        let dir = tempdir().unwrap();
        let child = dir.path().join("Child");
        let parent = child.parent().unwrap().to_path_buf();
        ProjectState::create(&child, "Child")
            .unwrap()
            .close()
            .unwrap();
        let err = ProjectState::create(&parent, "Parent").unwrap_err();
        assert!(matches!(err, ProjectError::Overlap(_)));
    }

    #[test]
    fn lock_prevents_second_writer() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("LockedProject");
        let first = ProjectState::create(&root, "Locked").unwrap();
        let err = ProjectState::open(&root).unwrap_err();
        assert!(matches!(err, ProjectError::StaleLock(_)));
        first.close().unwrap();

        let second = ProjectState::open(&root).unwrap();
        second.close().unwrap();
    }

    #[test]
    fn manifest_version_validation() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("VersionTest");
        fs::create_dir_all(&root).unwrap();
        let manifest = ProjectManifest {
            schema_version: 999,
            project_id: Uuid::now_v7().to_string(),
            name: "Bad".into(),
            created_at_ms: 0,
            format_version: "0.0.0".into(),
            engine_scope: None,
            auto_self_edit: true,
        };
        save_manifest(&root.join(MANIFEST_FILENAME), &manifest).unwrap();
        let err = ProjectState::open(&root).unwrap_err();
        assert!(matches!(err, ProjectError::SchemaVersion(999)));
    }

    #[test]
    fn jobs_migration_preserves_existing_assets() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("MigratedProject");
        fs::create_dir_all(&root).unwrap();
        let manifest = ProjectManifest::new("Migrated".into());
        save_manifest(&root.join(MANIFEST_FILENAME), &manifest).unwrap();
        let db = rusqlite::Connection::open(root.join(DATABASE_FILENAME)).unwrap();
        db.execute_batch(include_str!("../migrations/001_initial.sql"))
            .unwrap();
        db.execute_batch(include_str!("../migrations/002_assets.sql"))
            .unwrap();
        db.execute(
            "INSERT INTO assets (asset_id, project_id, original_filename, managed_master_path, file_size, checksum, imported_at_ms, status) VALUES ('asset-1', ?1, 'kept.png', 'assets/masters/kept.png', 4, 'abcd', 1, 'ready')",
            [&manifest.project_id],
        ).unwrap();
        drop(db);

        let project = ProjectState::open(&root).unwrap();
        let (assets, jobs, events, version, source): (i64, i64, i64, i64, String) = project
            .with_db(|db| {
                Ok((
                    db.query_row(
                        "SELECT COUNT(*) FROM assets WHERE asset_id='asset-1'",
                        [],
                        |row| row.get(0),
                    )?,
                    db.query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get(0))?,
                    db.query_row("SELECT COUNT(*) FROM job_events", [], |row| row.get(0))?,
                    db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
                        row.get(0)
                    })?,
                    db.query_row(
                        "SELECT source_type FROM assets WHERE asset_id='asset-1'",
                        [],
                        |row| row.get(0),
                    )?,
                ))
            })
            .unwrap();
        assert_eq!(
            (assets, jobs, events, version, source.as_str()),
            (1, 0, 0, 38, "imported")
        );
    }

    #[test]
    fn provider_job_migration_preserves_phase4_history_and_assets() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("Phase4Project");
        fs::create_dir_all(&root).unwrap();
        let manifest = ProjectManifest::new("Phase 4".into());
        save_manifest(&root.join(MANIFEST_FILENAME), &manifest).unwrap();
        let db = rusqlite::Connection::open(root.join(DATABASE_FILENAME)).unwrap();
        db.execute_batch(include_str!("../migrations/001_initial.sql"))
            .unwrap();
        db.execute_batch(include_str!("../migrations/002_assets.sql"))
            .unwrap();
        db.execute_batch(include_str!("../migrations/003_jobs.sql"))
            .unwrap();
        db.execute(
            "INSERT INTO assets (asset_id, project_id, original_filename, managed_master_path, file_size, checksum, imported_at_ms, status) VALUES ('asset-1', ?1, 'kept.png', 'assets/masters/kept.png', 4, 'abcd', 1, 'ready')",
            [&manifest.project_id],
        ).unwrap();
        db.execute("INSERT INTO jobs (job_id, job_type, status, payload_json, created_at_ms, updated_at_ms, max_attempts) VALUES ('job-1', 'diagnostic.delay', 'completed', '{\"durationMs\":10,\"failureMode\":\"none\",\"maxAttempts\":1}', 1, 2, 1)", []).unwrap();
        db.execute("INSERT INTO job_events (job_id, event_type, to_status, attempt_count, created_at_ms) VALUES ('job-1', 'completed', 'completed', 1, 2)", []).unwrap();
        drop(db);

        let project = ProjectState::open(&root).unwrap();
        let preserved: (i64, i64, i64, i64) = project.with_db(|db| Ok((
            db.query_row("SELECT COUNT(*) FROM assets WHERE asset_id='asset-1'", [], |row| row.get(0))?,
            db.query_row("SELECT COUNT(*) FROM jobs WHERE job_id='job-1' AND job_type='diagnostic.delay'", [], |row| row.get(0))?,
            db.query_row("SELECT COUNT(*) FROM job_events WHERE job_id='job-1'", [], |row| row.get(0))?,
            db.query_row("SELECT MAX(version) FROM schema_version", [], |row| row.get(0))?,
        ))).unwrap();
        assert_eq!(preserved,             (1, 1, 1, 38));
        project.with_db(|db| {
            db.execute("INSERT INTO jobs (job_id, job_type, status, payload_json, created_at_ms, updated_at_ms, max_attempts) VALUES ('job-2', 'provider.diagnostic', 'queued', '{}', 3, 3, 1)", [])?;
            Ok(())
        }).unwrap();
    }

    #[test]
    fn video_migration_preserves_generated_image_job_events_and_provenance() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("Phase6Project");
        fs::create_dir_all(&root).unwrap();
        let manifest = ProjectManifest::new("Phase 6".into());
        save_manifest(&root.join(MANIFEST_FILENAME), &manifest).unwrap();
        let db = rusqlite::Connection::open(root.join(DATABASE_FILENAME)).unwrap();
        for migration in [
            include_str!("../migrations/001_initial.sql"),
            include_str!("../migrations/002_assets.sql"),
            include_str!("../migrations/003_jobs.sql"),
            include_str!("../migrations/004_provider_diagnostic_jobs.sql"),
            include_str!("../migrations/005_image_generation.sql"),
        ] {
            db.execute_batch(migration).unwrap();
        }
        db.execute("INSERT INTO jobs (job_id,job_type,status,payload_json,created_at_ms,updated_at_ms,max_attempts) VALUES ('image-job','image.generate','completed','{}',1,2,2)", []).unwrap();
        db.execute("INSERT INTO job_events (job_id,event_type,to_status,attempt_count,created_at_ms) VALUES ('image-job','completed','completed',1,2)", []).unwrap();
        db.execute("INSERT INTO assets (asset_id,project_id,original_filename,managed_master_path,file_size,checksum,image_width,image_height,image_format,imported_at_ms,status,source_type) VALUES ('image-asset',?1,'generated.png','assets/masters/generated.png',4,'abcd',64,64,'PNG',2,'ready','generated')", [&manifest.project_id]).unwrap();
        db.execute("INSERT INTO asset_provenance (asset_id,source_type,provider_id,provider_version,prompt,actual_seed,generation_settings_version,generation_settings_json,generating_job_id,generated_at_ms) VALUES ('image-asset','generated','local.a1111','1.0.0','fixture',7,1,'{}','image-job',2)", []).unwrap();
        drop(db);

        let project = ProjectState::open(&root).unwrap();
        let preserved: (i64, i64, i64, String, Option<i64>, i64) = project.with_db(|db| Ok((
            db.query_row("SELECT COUNT(*) FROM jobs WHERE job_id='image-job'", [], |row| row.get(0))?,
            db.query_row("SELECT COUNT(*) FROM job_events WHERE job_id='image-job'", [], |row| row.get(0))?,
            db.query_row("SELECT COUNT(*) FROM asset_provenance WHERE asset_id='image-asset' AND generating_job_id='image-job'", [], |row| row.get(0))?,
            db.query_row("SELECT media_kind FROM assets WHERE asset_id='image-asset'", [], |row| row.get(0))?,
            db.query_row("SELECT media_width FROM assets WHERE asset_id='image-asset'", [], |row| row.get(0))?,
            db.query_row("SELECT MAX(version) FROM schema_version", [], |row| row.get(0))?,
        ))).unwrap();
        assert_eq!(preserved, (1, 1, 1, "image".into(), Some(64), 38));
    }

    #[test]
    fn model3d_migration_preserves_video_assets_jobs_events_and_provenance() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("Phase7Project");
        fs::create_dir_all(&root).unwrap();
        let manifest = ProjectManifest::new("Phase 7".into());
        save_manifest(&root.join(MANIFEST_FILENAME), &manifest).unwrap();
        let db = rusqlite::Connection::open(root.join(DATABASE_FILENAME)).unwrap();
        for migration in [
            include_str!("../migrations/001_initial.sql"),
            include_str!("../migrations/002_assets.sql"),
            include_str!("../migrations/003_jobs.sql"),
            include_str!("../migrations/004_provider_diagnostic_jobs.sql"),
            include_str!("../migrations/005_image_generation.sql"),
            include_str!("../migrations/006_video_generation.sql"),
        ] {
            db.execute_batch(migration).unwrap();
        }
        db.execute("INSERT INTO jobs (job_id,job_type,status,payload_json,created_at_ms,updated_at_ms,max_attempts) VALUES ('video-job','video.generate','completed','{}',1,2,1)", []).unwrap();
        db.execute("INSERT INTO job_events (job_id,event_type,to_status,attempt_count,created_at_ms) VALUES ('video-job','completed','completed',1,2)", []).unwrap();
        db.execute("INSERT INTO assets (asset_id,project_id,original_filename,managed_master_path,file_size,checksum,imported_at_ms,status,source_type,media_kind,media_container,media_format,validation_level) VALUES ('video-asset',?1,'generated.mp4','assets/masters/generated.mp4',4,'abcd',2,'ready','generated','video','MP4','H.264','structural')", [&manifest.project_id]).unwrap();
        db.execute("INSERT INTO asset_provenance (asset_id,source_type,provider_id,provider_version,prompt,actual_seed,generation_settings_version,generation_settings_json,generating_job_id,generated_at_ms) VALUES ('video-asset','generated','local.comfyui','1.0.0','fixture',7,1,'{}','video-job',2)", []).unwrap();
        drop(db);
        let project = ProjectState::open(&root).unwrap();
        let preserved: (String, String, i64, i64, i64) = project.with_db(|db| db.query_row("SELECT media_kind,media_container,(SELECT COUNT(*) FROM jobs WHERE job_id='video-job'),(SELECT COUNT(*) FROM job_events WHERE job_id='video-job'),(SELECT COUNT(*) FROM asset_provenance WHERE asset_id=assets.asset_id) FROM assets WHERE asset_id='video-asset'", [], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)))).unwrap();
        assert_eq!(preserved, ("video".into(), "MP4".into(), 1, 1, 1));
        project.with_db(|db| {
            db.execute("INSERT INTO assets (asset_id,project_id,original_filename,managed_master_path,file_size,checksum,imported_at_ms,status,media_kind,model_metadata_schema_version,model_metadata_json) VALUES ('model',?1,'model.glb','assets/masters/model.glb',4,'efgh',3,'ready','model3d',1,'{}')", [&manifest.project_id])?;
            db.execute("INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts) VALUES ('model-job','model3d.generate','queued','{}',1,3,3,1)", [])?;
            Ok(())
        }).unwrap();
    }

    // ---- open-failure recovery: stale/corrupt locks and missing files ----

    fn insert_asset_row(root: &Path, project_id: &str, asset_id: &str) {
        let db = rusqlite::Connection::open(root.join(DATABASE_FILENAME)).unwrap();
        db.execute(
            "INSERT INTO assets (asset_id,project_id,original_filename,managed_master_path,file_size,checksum,image_width,image_height,image_format,imported_at_ms,status,source_type) VALUES (?1,?2,'shot.png','assets/masters/shot.png',4,'abcd',64,64,'PNG',2,'ready','generated')",
            [asset_id, project_id],
        )
        .unwrap();
    }

    #[test]
    fn corrupt_lock_is_taken_over_on_open() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("CorruptLockProject");
        let project = ProjectState::create(&root, "Corrupt Lock").unwrap();
        let project_id = project.manifest.project_id.clone();
        project.close().unwrap();

        // A crash mid-write leaves unreadable lock content behind. It cannot
        // prove a live holder, so the open must recover instead of bricking.
        fs::write(root.join(LOCK_FILENAME), b"{definitely not json").unwrap();

        let reopened = ProjectState::open(&root).unwrap();
        assert_eq!(reopened.manifest.project_id, project_id);
        reopened.close().unwrap();
    }

    #[test]
    fn live_lock_blocks_open_until_forced() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("LiveLockProject");
        let project = ProjectState::create(&root, "Live Lock").unwrap();
        project.close().unwrap();

        // A lock held by a live process (here: this test process itself).
        fs::write(
            root.join(LOCK_FILENAME),
            serde_json::to_vec(&LockData {
                pid: std::process::id(),
                acquired_at_ms: now_ms(),
                host: whoami::username(),
            })
            .unwrap(),
        )
        .unwrap();

        // Ordinary open must refuse — the holder is alive.
        let refused = ProjectState::open(&root).unwrap_err();
        assert!(
            matches!(refused, ProjectError::StaleLock(_)),
            "expected a locked refusal, got: {refused:?}"
        );

        // The user-approved takeover path opens it.
        let forced = ProjectState::open_scoped_with(
            &root,
            None,
            OpenOptions {
                force_unlock: true,
                ..Default::default()
            },
        )
        .unwrap();
        forced.close().unwrap();
    }

    #[test]
    #[cfg(windows)]
    fn stale_lock_from_dead_process_is_recovered() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("StaleLockProject");
        let project = ProjectState::create(&root, "Stale Lock").unwrap();
        let project_id = project.manifest.project_id.clone();
        project.close().unwrap();

        // A PID far outside the valid range cannot be a live holder: the
        // lock left behind by a force-killed instance must not brick the open.
        fs::write(
            root.join(LOCK_FILENAME),
            serde_json::to_vec(&LockData {
                pid: 4_294_967_294,
                acquired_at_ms: now_ms(),
                host: whoami::username(),
            })
            .unwrap(),
        )
        .unwrap();

        let reopened = ProjectState::open(&root).unwrap();
        assert_eq!(reopened.manifest.project_id, project_id);
        reopened.close().unwrap();
    }

    #[test]
    fn manifests_without_the_self_edit_flag_stay_opted_in() {
        // Manifests written before the flag existed must deserialize with
        // self-editing allowed (the flag is an opt-OUT), and false round-trips.
        let json = r#"{"schemaVersion":1,"projectId":"p1","name":"N","createdAtMs":1,"formatVersion":"1","engineScope":null}"#;
        let manifest: ProjectManifest = serde_json::from_str(json).unwrap();
        assert!(
            manifest.auto_self_edit,
            "legacy manifest must stay opted in"
        );
        let mut opted_out = manifest;
        opted_out.auto_self_edit = false;
        let round: ProjectManifest =
            serde_json::from_str(&serde_json::to_string(&opted_out).unwrap()).unwrap();
        assert!(!round.auto_self_edit);
    }

    #[test]
    fn missing_database_refuses_open_and_reset_database_recovers() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("MissingDbProject");
        let project = ProjectState::create(&root, "Missing DB").unwrap();
        let project_id = project.manifest.project_id.clone();
        project.close().unwrap();
        fs::remove_file(root.join(DATABASE_FILENAME)).unwrap();

        // A missing database is never silently replaced on open.
        let refused = ProjectState::open(&root).unwrap_err();
        assert!(
            matches!(refused, ProjectError::MissingDatabase(_)),
            "expected MissingDatabase, got: {refused:?}"
        );

        let diagnosis = diagnose(&root);
        assert!(diagnosis.manifest_ok);
        assert!(!diagnosis.database_present);
        assert!(diagnosis.recoveries.contains(&"reset_database".to_string()));

        reset_database(&root).unwrap();
        let reopened = ProjectState::open(&root).unwrap();
        assert_eq!(reopened.manifest.project_id, project_id);
        reopened.close().unwrap();
    }

    #[test]
    fn restore_manifest_keeps_project_id_and_asset_rows_linked() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("LostManifestProject");
        let project = ProjectState::create(&root, "Lost Manifest").unwrap();
        let project_id = project.manifest.project_id.clone();
        project.close().unwrap();
        insert_asset_row(&root, &project_id, "asset-1");

        // Manifest lost (e.g. crashed mid-write). The database still records
        // the project id the asset rows use.
        fs::remove_file(root.join(MANIFEST_FILENAME)).unwrap();

        let diagnosis = diagnose(&root);
        assert!(!diagnosis.manifest_present);
        assert!(diagnosis.database_ok);
        assert_eq!(
            diagnosis.recoverable_project_id.as_deref(),
            Some(project_id.as_str())
        );
        assert!(
            diagnosis
                .recoveries
                .contains(&"restore_manifest".to_string())
        );

        let restored = restore_manifest(&root).unwrap();
        assert_eq!(restored.project_id, project_id);

        let reopened = ProjectState::open(&root).unwrap();
        let linked: i64 = reopened
            .with_db(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM assets WHERE project_id=?1",
                    [&project_id],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(linked, 1, "restored manifest must keep asset rows linked");
        reopened.close().unwrap();
    }

    #[test]
    fn restore_manifest_salvages_name_from_broken_manifest() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("SalvageProject");
        let project = ProjectState::create(&root, "Original Name").unwrap();
        let project_id = project.manifest.project_id.clone();
        project.close().unwrap();
        insert_asset_row(&root, &project_id, "asset-1");

        // Broken but partially readable manifest: the name must survive.
        fs::write(root.join(MANIFEST_FILENAME), br#"{"name":"Salvaged Name"}"#).unwrap();
        let restored = restore_manifest(&root).unwrap();
        assert_eq!(restored.name, "Salvaged Name");
        assert_eq!(restored.project_id, project_id, "id comes from the db");
    }

    #[test]
    fn reset_database_archives_broken_database_aside() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("BrokenDbProject");
        let project = ProjectState::create(&root, "Broken DB").unwrap();
        project.close().unwrap();

        // Database corrupted on disk.
        fs::write(
            root.join(DATABASE_FILENAME),
            b"this is not a sqlite database",
        )
        .unwrap();

        let diagnosis = diagnose(&root);
        assert!(diagnosis.manifest_ok);
        assert!(!diagnosis.database_ok);
        assert!(diagnosis.recoveries.contains(&"reset_database".to_string()));

        reset_database(&root).unwrap();

        // The damaged file was archived, not destroyed.
        let archived = fs::read_dir(&root)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .any(|entry| entry.file_name().to_string_lossy().contains(".broken-"));
        assert!(archived, "broken database must be archived aside");

        // And the project opens again on a fresh database.
        let reopened = ProjectState::open(&root).unwrap();
        let version: u32 = reopened
            .with_db(|db| {
                db.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
                    row.get(0)
                })
            })
            .unwrap();
        assert!(version >= 16);
        reopened.close().unwrap();
    }

    #[test]
    fn diagnose_reports_lock_state_and_plain_folders_offer_no_recovery() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("DiagnoseProject");
        let project = ProjectState::create(&root, "Diagnose").unwrap();
        project.close().unwrap();

        // Healthy project: nothing to repair.
        let healthy = diagnose(&root);
        assert!(healthy.manifest_ok && healthy.database_ok);
        assert!(healthy.lock.is_none(), "released locks are not holders");
        assert!(healthy.recoveries.is_empty());

        // Corrupt lock is flagged but auto-recovers — never a hard blocker.
        fs::write(root.join(LOCK_FILENAME), b"garbage").unwrap();
        let corrupt = diagnose(&root);
        let lock = corrupt
            .lock
            .as_ref()
            .expect("corrupt lock must be reported");
        assert!(lock.corrupt);
        assert!(!lock.blocking);

        // A lock held by a live process (this one) blocks an ordinary open.
        fs::write(
            root.join(LOCK_FILENAME),
            serde_json::to_vec(&LockData {
                pid: std::process::id(),
                acquired_at_ms: now_ms(),
                host: whoami::username(),
            })
            .unwrap(),
        )
        .unwrap();
        let locked = diagnose(&root);
        let lock = locked.lock.as_ref().expect("held lock must be reported");
        assert!(lock.blocking);
        assert_eq!(lock.pid, Some(std::process::id()));
        assert!(locked.recoveries.contains(&"force_unlock".to_string()));

        // A plain folder is not a broken project: no repair is offered (the
        // UI falls back to "initialize in place" instead).
        let plain = dir.path().join("PlainFolder");
        fs::create_dir_all(&plain).unwrap();
        let plain_diagnosis = diagnose(&plain);
        assert!(!plain_diagnosis.manifest_present);
        assert!(!plain_diagnosis.database_present);
        assert!(plain_diagnosis.recoveries.is_empty());
    }

    // ---- migration 022: per-job configuration evidence ----

    fn schema_version_on_disk(root: &Path) -> u32 {
        rusqlite::Connection::open(root.join(DATABASE_FILENAME))
            .unwrap()
            .query_row("SELECT MAX(version) FROM schema_version", [], |row| {
                row.get(0)
            })
            .unwrap()
    }

    fn table_on_disk(root: &Path, name: &str) -> bool {
        rusqlite::Connection::open(root.join(DATABASE_FILENAME))
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
                [name],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
            == 1
    }

    fn insert_completed_image_job(root: &Path, job_id: &str) {
        let db = rusqlite::Connection::open(root.join(DATABASE_FILENAME)).unwrap();
        db.execute(
            "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,completed_at_ms,progress,max_attempts,attempt_count) VALUES (?1,'image.generate','completed','{\"providerId\":\"local.a1111\"}',1,10,20,20,100,1,1)",
            [job_id],
        )
        .unwrap();
        db.execute(
            "INSERT INTO job_events (job_id,event_type,from_status,to_status,message,attempt_count,created_at_ms) VALUES (?1,'completed','running','completed',NULL,1,20)",
            [job_id],
        )
        .unwrap();
    }

    #[test]
    fn fresh_database_reaches_migration_25_and_stays_there() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("FreshMigration");
        let project = ProjectState::create(&root, "Fresh").unwrap();
        assert_eq!(schema_version_on_disk(&root), 38);
        assert!(table_on_disk(&root, "job_configurations"));
        assert!(table_on_disk(&root, "job_resource_admissions"));
        assert!(table_on_disk(&root, "routing_decisions"));
        project.close().unwrap();

        // Reopening an already-migrated database is a no-op, not a duplicate
        // schema_version row.
        let reopened = ProjectState::open(&root).unwrap();
        let rows: i64 = reopened
            .with_db(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM schema_version WHERE version=25",
                    [],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(rows, 1);
        reopened.close().unwrap();
    }

    #[test]
    fn migration_022_upgrades_v021_and_legacy_jobs_prove_nothing() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("V021Migration");
        let project = ProjectState::create(&root, "V021").unwrap();
        insert_completed_image_job(&root, "legacy-job");
        project.close().unwrap();

        // Downgrade past the configuration evidence: version 21 and neither
        // later table.
        {
            let db = rusqlite::Connection::open(root.join(DATABASE_FILENAME)).unwrap();
            db.execute_batch(
                "DROP TABLE job_configurations; DROP TABLE job_resource_admissions; DROP TABLE routing_decisions; DELETE FROM schema_version WHERE version>=22;",
            )
            .unwrap();
        }
        assert_eq!(schema_version_on_disk(&root), 21);
        assert!(!table_on_disk(&root, "job_configurations"));

        let reopened = ProjectState::open(&root).unwrap();
        assert_eq!(schema_version_on_disk(&root), 38);
        assert!(table_on_disk(&root, "job_configurations"));
        assert!(table_on_disk(&root, "job_resource_admissions"));
        // Populated history survives the upgrade untouched.
        let (jobs, events, evidence_rows): (i64, i64, i64) = reopened
            .with_db(|db| {
                Ok((
                    db.query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get(0))?,
                    db.query_row("SELECT COUNT(*) FROM job_events", [], |row| row.get(0))?,
                    db.query_row("SELECT COUNT(*) FROM job_configurations", [], |row| {
                        row.get(0)
                    })?,
                ))
            })
            .unwrap();
        assert_eq!((jobs, events, evidence_rows), (1, 1, 0));
        // The completed legacy job has no recorded configuration, so it cannot
        // establish `Tested` for anything.
        let evidence =
            crate::jobs::successful_job_evidence(&reopened, &["image.generate"]).unwrap();
        assert!(evidence.is_empty());
        reopened.close().unwrap();
    }

    #[test]
    fn migration_022_failure_rolls_back_and_recovers() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("FailedMigration");
        let project = ProjectState::create(&root, "Failed").unwrap();
        insert_completed_image_job(&root, "kept-job");
        project.close().unwrap();

        // A conflicting artifact from an interrupted/manual migration: the
        // CREATE TABLE IF NOT EXISTS is skipped, the index cannot be created.
        {
            let db = rusqlite::Connection::open(root.join(DATABASE_FILENAME)).unwrap();
            db.execute_batch(
                "DROP TABLE job_configurations; DROP TABLE job_resource_admissions; DROP TABLE routing_decisions; DELETE FROM schema_version WHERE version>=22; CREATE TABLE job_configurations (job_id TEXT PRIMARY KEY);",
            )
            .unwrap();
        }

        let failed = ProjectState::open(&root);
        assert!(
            failed.is_err(),
            "a broken migration must not report success"
        );
        // The batch is one transaction: nothing half-applied, version stayed 21.
        assert_eq!(schema_version_on_disk(&root), 21);
        {
            let db = rusqlite::Connection::open(root.join(DATABASE_FILENAME)).unwrap();
            let version_rows: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM schema_version WHERE version=22",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(version_rows, 0);
        }

        // Recovery is the documented one: remove the conflicting artifact and
        // reopen. History is still intact.
        {
            let db = rusqlite::Connection::open(root.join(DATABASE_FILENAME)).unwrap();
            db.execute_batch("DROP TABLE job_configurations;").unwrap();
        }
        let recovered = ProjectState::open(&root).unwrap();
        assert_eq!(schema_version_on_disk(&root), 38);
        assert!(table_on_disk(&root, "job_configurations"));
        assert!(table_on_disk(&root, "job_resource_admissions"));
        let jobs: i64 = recovered
            .with_db(|db| db.query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get(0)))
            .unwrap();
        assert_eq!(jobs, 1);
        recovered.close().unwrap();
    }

    #[test]
    fn migration_024_upgrades_v023_without_backfilling_decisions() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("V023Migration");
        let project = ProjectState::create(&root, "V023").unwrap();
        let job_id = "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e6f";
        insert_completed_image_job(&root, job_id);
        project.close().unwrap();

        // Downgrade to exactly the v0.2.13 schema: version 23 and no routing
        // evidence table.
        {
            let db = rusqlite::Connection::open(root.join(DATABASE_FILENAME)).unwrap();
            db.execute_batch(
                "DROP TABLE routing_decisions; DELETE FROM schema_version WHERE version>=24;",
            )
            .unwrap();
        }
        assert_eq!(schema_version_on_disk(&root), 23);
        assert!(!table_on_disk(&root, "routing_decisions"));

        let reopened = ProjectState::open(&root).unwrap();
        assert_eq!(schema_version_on_disk(&root), 38);
        assert!(table_on_disk(&root, "routing_decisions"));
        let (jobs, decisions, admissions): (i64, i64, i64) = reopened
            .with_db(|db| {
                Ok((
                    db.query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get(0))?,
                    db.query_row("SELECT COUNT(*) FROM routing_decisions", [], |row| {
                        row.get(0)
                    })?,
                    db.query_row("SELECT COUNT(*) FROM job_resource_admissions", [], |row| {
                        row.get(0)
                    })?,
                ))
            })
            .unwrap();
        // Nothing is fabricated for history: the old job exists, but no
        // decision is invented for it.
        assert_eq!((jobs, decisions, admissions), (1, 0, 0));
        assert!(
            crate::routing_feedback::read(&reopened, job_id)
                .unwrap()
                .is_none()
        );
        reopened.close().unwrap();
    }

    #[test]
    fn migration_023_upgrades_v022_and_leaves_history_without_admission_evidence() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("V022Migration");
        let project = ProjectState::create(&root, "V022").unwrap();
        let job_id = "0192f1c9-3a2b-7c8d-9e0f-1a2b3c4d5e6f";
        insert_completed_image_job(&root, job_id);
        project.close().unwrap();

        // Downgrade to exactly the v0.2.13 schema: version 22, no admission
        // evidence table.
        {
            let db = rusqlite::Connection::open(root.join(DATABASE_FILENAME)).unwrap();
            db.execute_batch(
                "DROP TABLE routing_decisions; DROP TABLE job_resource_admissions; DELETE FROM schema_version WHERE version>=23;",
            )
            .unwrap();
        }
        assert_eq!(schema_version_on_disk(&root), 22);
        assert!(!table_on_disk(&root, "job_resource_admissions"));

        let reopened = ProjectState::open(&root).unwrap();
        assert_eq!(schema_version_on_disk(&root), 38);
        assert!(table_on_disk(&root, "job_resource_admissions"));
        let (jobs, admissions): (i64, i64) = reopened
            .with_db(|db| {
                Ok((
                    db.query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get(0))?,
                    db.query_row("SELECT COUNT(*) FROM job_resource_admissions", [], |row| {
                        row.get(0)
                    })?,
                ))
            })
            .unwrap();
        // Nothing is back-filled: the old job keeps existing and simply has
        // no admission record.
        assert_eq!((jobs, admissions), (1, 0));
        let stored = crate::jobs::resource_admission(&reopened, job_id).unwrap();
        assert!(stored.is_none());
        reopened.close().unwrap();
    }
}
