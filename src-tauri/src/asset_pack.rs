//! R10-G3 — genre-agnostic asset-pack orchestration.
//!
//! A pack is a user-level collection of heterogeneous assets planned,
//! executed, and released as one unit (e.g. "a medieval village starter
//! pack": concept image, building, character, props, terrain). The medieval
//! wording is one example only: planning is capability-based
//! ([`crate::orchestrator::TaskCapability`]) and never genre-specific —
//! racing, horror, sci-fi, anime, low-poly, architectural and generic packs
//! flow through the identical code path.
//!
//! ## Layering
//!
//! Packs reuse the canonical infrastructure; they do not fork it:
//!
//! * member execution dispatches through the canonical
//!   `jobs::create_*_with_id` creation paths with deterministic
//!   pack-member-attempt ids, so provider admission, R9 resource gates,
//!   single-flight, validation and the jobs table stay the single source
//!   of truth;
//! * failure classification reuses
//!   [`crate::orchestrator::classify_job_failure`] and the retry allowlist
//!   (`FailureKind::is_retryable`) plus the worker's own per-row `retryable`
//!   flag — the same dual gate as G2;
//! * output ownership reuses `asset_provenance.generating_job_id` plus the
//!   `assets.project_id` check;
//! * terminal semantics mirror G1/G2: terminal member states never reopen
//!   except through an explicit, budget-checked retry.
//!
//! What packs add is the grouping layer G1/G2 deliberately lack: a pack
//! row, member rows with required/optional semantics, a dependency DAG,
//! shared style inheritance, revision-bound approvals, partial completion,
//! member-scoped retry that never regenerates successful siblings, and a
//! final validation gate that derives releasability from persisted rows.
//!
//! ## No background work
//!
//! Like the G1 driver, [`advance_pack`] is explicitly invoked. There is no
//! scheduler, no thread, no sleep-based wait: each pass reloads persisted
//! state, reconciles linked jobs, authorizes retries, and dispatches at
//! most one claim per eligible member. Dispatch refusals (provider,
//! resource, unresolvable input, unsupported capability) defer honestly and
//! never burn attempt budget — only real job creation mints an attempt.

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::orchestrator::{FailureKind, TaskCapability, classify_job_failure};
use crate::project::{ProjectError, ProjectState};

/// Deterministic job identity for one pack-member attempt.
///
/// Same namespaced scheme as the G1 task-attempt id, with a distinct
/// namespace so a pack attempt can never collide with a plan-task attempt
/// even for identical member/task coordinates.
pub fn pack_attempt_job_id(pack_id: &str, member_id: &str, attempt: u32) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"nexora-pack-member-attempt/v1\0");
    hasher.update(pack_id.as_bytes());
    hasher.update([0]);
    hasher.update(member_id.as_bytes());
    hasher.update([0]);
    hasher.update(attempt.to_be_bytes());
    let digest = hasher.finalize();
    let mut bytes: [u8; 16] = digest[..16].try_into().unwrap_or([0u8; 16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).to_string()
}

/// Appended to every pack write: the statement only affects rows while the
/// project's fence row still names this session's ownership epoch.
///
/// The subquery is evaluated inside the same statement (and transaction), and a
/// takeover advances the epoch with a write to the same database, so SQLite
/// orders the two: a superseded session's write either committed before the
/// advance or now affects no rows. This is the authoritative fence — a lock-file
/// read is not, because it cannot be part of the same atomic step.
///
/// The bare `?` binds the epoch as the statement's last parameter.
const FENCE: &str = " AND (SELECT epoch FROM project_fence WHERE id = 1) = ?";

/// The ownership epoch this session published, for the fence above.
fn fence_epoch(project: &ProjectState) -> i64 {
    project.fence_epoch()
}

/// Fail closed when a write returned zero rows because this session's epoch is
/// no longer the project's: the caller then reports a stale-owner refusal rather
/// than "already handled".
fn stale_owner(project: &ProjectState) -> Result<bool, PackError> {
    let epoch = fence_epoch(project);
    project
        .with_db(|db| {
            db.query_row(
                "SELECT COALESCE((SELECT epoch FROM project_fence WHERE id = 1), -1) <> ?1",
                rusqlite::params![epoch],
                |row| row.get::<_, bool>(0),
            )
        })
        .map_err(PackError::from)
}

/// Refuse to start a pack mutation without an ownership proof.
///
/// This is a non-atomic early refusal (it reads the lock file): a session whose
/// lock is gone reports it instead of discovering it through zero affected rows.
/// The SQL fence is the guarantee; this only makes the common case legible.
fn require_owner(project: &ProjectState, what: &str) -> Result<i64, PackError> {
    project
        .lock_ownership()
        .map(|proof| proof.epoch())
        .ok_or_else(|| PackError(format!("{what}: this session no longer owns the project")))
}

/// The refusal a fenced write reports when this session's epoch is gone.
fn stale_owner_error(what: &str) -> PackError {
    PackError(format!(
        "project ownership was taken over before {what}; nothing was written"
    ))
}

/// Classify a write that affected no rows.
///
/// `Ok(())` means the zero rows came from the statement's own revision/state
/// predicates while this session still holds the project, so the caller keeps
/// its ordinary interpretation (lost race, already handled, nothing to do).
/// An explicit stale-owner refusal is raised only when the project's epoch has
/// moved past this session's.
///
/// This read is NOT the guarantee: the statement's epoch predicate is. A
/// takeover that lands between the refused write and this read is still refused
/// (conservatively reported as stale-owner); a takeover after it is caught by
/// the next fenced write. Callers must never run this inside an open `with_db`
/// closure (it takes the database lock itself); inside a transaction, query the
/// fence row through that transaction instead.
fn reject_stale_write(
    project: &ProjectState,
    changed: usize,
    what: &str,
) -> Result<(), PackError> {
    if changed == 0 && stale_owner(project)? {
        return Err(stale_owner_error(what));
    }
    Ok(())
}

/// Stale-ownership refusal, distinguishable from an ordinary state race.
fn stale_refusal(project: &ProjectState, what: &str) -> Result<(), PackError> {
    if stale_owner(project)? {
        return Err(stale_owner_error(what));
    }
    Ok(())
}

#[derive(Debug)]
pub struct PackError(pub String);

impl fmt::Display for PackError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for PackError {}

impl From<ProjectError> for PackError {
    fn from(error: ProjectError) -> Self {
        PackError(error.to_string())
    }
}

impl From<rusqlite::Error> for PackError {
    fn from(error: rusqlite::Error) -> Self {
        PackError(error.to_string())
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

// ── Pack state machine ─────────────────────────────────────────────────────

/// Persisted pack lifecycle. `PartiallyComplete` is a settled outcome for
/// the driver (nothing left dispatchable), not a doorway back into
/// execution: only an explicit member retry revives the pack.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PackState {
    Planned,
    AwaitingApproval,
    Ready,
    Running,
    PartiallyComplete,
    Completed,
    Failed,
    Cancelled,
    Blocked,
}

impl PackState {
    pub fn as_str(self) -> &'static str {
        match self {
            PackState::Planned => "planned",
            PackState::AwaitingApproval => "awaiting_approval",
            PackState::Ready => "ready",
            PackState::Running => "running",
            PackState::PartiallyComplete => "partially_complete",
            PackState::Completed => "completed",
            PackState::Failed => "failed",
            PackState::Cancelled => "cancelled",
            PackState::Blocked => "blocked",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.as_str() == value)
    }

    pub const ALL: [PackState; 9] = [
        PackState::Planned,
        PackState::AwaitingApproval,
        PackState::Ready,
        PackState::Running,
        PackState::PartiallyComplete,
        PackState::Completed,
        PackState::Failed,
        PackState::Cancelled,
        PackState::Blocked,
    ];

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            PackState::Completed
                | PackState::PartiallyComplete
                | PackState::Failed
                | PackState::Cancelled
        )
    }
}

/// Whether a persisted pack transition is legal. Terminal states never
/// reopen through sync or dispatch — only [`authorize_pack_retries`] /
/// [`retry_member`] move a settled pack back into execution, and only via
/// `Running` with a still-valid retry.
fn pack_transition_allowed(from: PackState, to: PackState) -> bool {
    use PackState::*;
    match (from, to) {
        (a, b) if a == b => true,
        (Planned, AwaitingApproval) | (Planned, Ready) | (Planned, Cancelled) => true,
        // First execution pass derives Running straight from Planned; a
        // pack whose required work is already terminal derives Failed.
        (Planned, Running) | (Planned, Failed) => true,
        (AwaitingApproval, Ready) | (AwaitingApproval, Cancelled) | (AwaitingApproval, Planned) => {
            true
        }
        // Approval released a member: the pack runs straight from the gate.
        (AwaitingApproval, Running) => true,
        // A revision bump re-arms the approval gate mid-run: dispatch of
        // new work halts until re-approval, and the state says so.
        // In-flight `Running` work keeps executing under the driver's
        // dispatch-time gates; terminal outcomes never re-arm.
        (Running, AwaitingApproval) | (Blocked, AwaitingApproval) => true,
        (Ready, Running) | (Ready, Cancelled) | (Ready, Blocked) => true,
        (Running, PartiallyComplete)
        | (Running, Completed)
        | (Running, Failed)
        | (Running, Cancelled)
        | (Running, Blocked)
        | (Running, Ready) => true,
        (Blocked, Running) | (Blocked, Cancelled) | (Blocked, Failed) => true,
        // Explicit retry revival from settled outcomes.
        (Failed, Running) | (PartiallyComplete, Running) | (Completed, Running) => true,
        _ => false,
    }
}

// ── Member state machine ───────────────────────────────────────────────────

/// Persisted member lifecycle. `Blocked` means "waiting on a dependency
/// that failed/was cancelled/is incomplete" — always distinguishable from
/// `Failed` (its own job failed) and `Cancelled` (explicitly cancelled).
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberState {
    Planned,
    AwaitingApproval,
    Ready,
    Running,
    Completed,
    Failed,
    Blocked,
    Cancelled,
}

impl MemberState {
    pub fn as_str(self) -> &'static str {
        match self {
            MemberState::Planned => "planned",
            MemberState::AwaitingApproval => "awaiting_approval",
            MemberState::Ready => "ready",
            MemberState::Running => "running",
            MemberState::Completed => "completed",
            MemberState::Failed => "failed",
            MemberState::Blocked => "blocked",
            MemberState::Cancelled => "cancelled",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.as_str() == value)
    }

    pub const ALL: [MemberState; 8] = [
        MemberState::Planned,
        MemberState::AwaitingApproval,
        MemberState::Ready,
        MemberState::Running,
        MemberState::Completed,
        MemberState::Failed,
        MemberState::Blocked,
        MemberState::Cancelled,
    ];

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            MemberState::Completed | MemberState::Failed | MemberState::Cancelled
        )
    }
}

/// Canonical member transition table, shared by the driver, approval,
/// cancellation, retry and recovery paths (all of which enforce it
/// through conditional SQL) and by the adversarial transition-matrix
/// test. Terminal states never reopen except `Failed` → `Ready` through
/// an explicit, budget-checked retry authorization.
pub(crate) fn member_transition_allowed(from: MemberState, to: MemberState) -> bool {
    use MemberState::*;
    match (from, to) {
        (a, b) if a == b => true,
        (Planned, AwaitingApproval) | (Planned, Ready) | (Planned, Cancelled) => true,
        (AwaitingApproval, Ready) | (AwaitingApproval, Planned) | (AwaitingApproval, Cancelled) => {
            true
        }
        (Ready, Running) | (Ready, Cancelled) | (Ready, Blocked) => true,
        (Running, Completed)
        | (Running, Failed)
        | (Running, Cancelled)
        | (Running, Ready)
        | (Running, Blocked) => true,
        (Blocked, Ready) | (Blocked, Planned) | (Blocked, Cancelled) => true,
        // Explicit retry revival: only Failed re-enters execution, via Ready.
        (Failed, Ready) => true,
        _ => false,
    }
}

// ── Planning ───────────────────────────────────────────────────────────────

/// Shared style/reference block. Keys are free-form capability-neutral
/// descriptors (`art_style`, `palette`, `lighting`, …); hard constraints
/// are keys the member must not contradict.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct StyleSpec {
    #[serde(default)]
    pub values: BTreeMap<String, String>,
    /// Keys a member override must match exactly when present in the base.
    #[serde(default)]
    pub hard: BTreeSet<String>,
}

impl StyleSpec {
    /// Deterministic merge: base values, member overrides win, except a
    /// contradicting hard key is rejected rather than silently dropped.
    pub fn merge(
        &self,
        member: &BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, String>, PackError> {
        for key in self.hard.iter() {
            if let (Some(base), Some(want)) = (self.values.get(key), member.get(key))
                && base.trim() != want.trim()
            {
                return Err(PackError(format!(
                    "member style contradicts pack hard constraint '{key}': pack requires '{base}'"
                )));
            }
        }
        let mut merged = self.values.clone();
        for (key, value) in member {
            merged.insert(key.clone(), value.clone());
        }
        Ok(merged)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct MemberSpec {
    pub member_id: String,
    pub capability: String,
    pub prompt: String,
    pub required: bool,
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// Optional dependencies: the member may run when they fail/cancel, and
    /// their failure never blocks or fails this member.
    #[serde(default)]
    pub optional_depends_on: Vec<String>,
    #[serde(default)]
    pub style_override: BTreeMap<String, String>,
    #[serde(default)]
    pub approval_required: bool,
    #[serde(default)]
    pub max_attempts: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PackSpec {
    pub pack_id: String,
    pub goal: String,
    #[serde(default)]
    pub style: StyleSpec,
    #[serde(default)]
    pub reference_ids: Vec<String>,
    #[serde(default)]
    pub pack_approval_required: bool,
    pub members: Vec<MemberSpec>,
}

fn valid_id(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= 128
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

fn validate_specs(spec: &PackSpec) -> Result<(), PackError> {
    if !valid_id(&spec.pack_id) {
        return Err(PackError(
            "pack_id must be a non-empty id (<=128 chars)".into(),
        ));
    }
    if spec.goal.trim().is_empty() || spec.goal.len() > 4000 {
        return Err(PackError(
            "pack goal must be non-empty (<=4000 chars)".into(),
        ));
    }
    if spec.members.is_empty() {
        return Err(PackError("a pack must declare at least one member".into()));
    }
    if spec.members.len() > 64 {
        return Err(PackError("a pack holds at most 64 members".into()));
    }
    let mut seen = BTreeSet::new();
    for member in &spec.members {
        if !valid_id(&member.member_id) {
            return Err(PackError(format!(
                "member id '{}' is not a valid id",
                member.member_id
            )));
        }
        if !seen.insert(member.member_id.clone()) {
            return Err(PackError(format!(
                "duplicate member id '{}'",
                member.member_id
            )));
        }
        if TaskCapability::parse(&member.capability).is_none() {
            return Err(PackError(format!(
                "member '{}' names unknown capability '{}'",
                member.member_id, member.capability
            )));
        }
        if member.prompt.trim().is_empty() || member.prompt.len() > 2000 {
            return Err(PackError(format!(
                "member '{}' prompt must be non-empty (<=2000 chars)",
                member.member_id
            )));
        }
        if member.depends_on.contains(&member.member_id)
            || member.optional_depends_on.contains(&member.member_id)
        {
            return Err(PackError(format!(
                "member '{}' depends on itself",
                member.member_id
            )));
        }
        if let Some(max) = member.max_attempts
            && (max == 0 || max > 5)
        {
            return Err(PackError(format!(
                "member '{}' max_attempts must be 1..=5",
                member.member_id
            )));
        }
    }
    // Every dependency must name a member of THIS pack (cross-pack
    // references are refused, never silently adopted).
    for member in &spec.members {
        for dep in member
            .depends_on
            .iter()
            .chain(member.optional_depends_on.iter())
        {
            if !seen.contains(dep) {
                return Err(PackError(format!(
                    "member '{}' depends on unknown member '{dep}' (cross-pack dependencies are not allowed)",
                    member.member_id
                )));
            }
        }
    }
    // Cycle detection over required edges (optional edges cannot block, so
    // they cannot deadlock; required edges must be acyclic).
    let mut order: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for member in &spec.members {
        order.insert(
            member.member_id.as_str(),
            member.depends_on.iter().map(String::as_str).collect(),
        );
    }
    let mut color: BTreeMap<&str, u8> = BTreeMap::new();
    fn visit<'a>(
        node: &'a str,
        edges: &BTreeMap<&'a str, Vec<&'a str>>,
        color: &mut BTreeMap<&'a str, u8>,
        stack: &mut Vec<&'a str>,
    ) -> Result<(), PackError> {
        color.insert(node, 1);
        stack.push(node);
        if let Some(deps) = edges.get(node) {
            for dep in deps {
                match color.get(dep).copied().unwrap_or(0) {
                    1 => {
                        stack.push(dep);
                        return Err(PackError(format!(
                            "dependency cycle detected: {}",
                            stack.join(" -> ")
                        )));
                    }
                    0 => visit(dep, edges, color, stack)?,
                    _ => {}
                }
            }
        }
        stack.pop();
        color.insert(node, 2);
        Ok(())
    }
    for member in &spec.members {
        if color.get(member.member_id.as_str()).copied().unwrap_or(0) == 0 {
            let mut stack = Vec::new();
            visit(member.member_id.as_str(), &order, &mut color, &mut stack)?;
        }
    }
    // Style hard-constraint check per member (fail at plan time, not
    // mid-execution).
    for member in &spec.members {
        spec.style.merge(&member.style_override)?;
    }
    Ok(())
}

// ── Persisted rows ─────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
pub struct PackPlan {
    pub pack_id: String,
    pub project_id: String,
    pub goal: String,
    pub state: PackState,
    pub revision: i64,
    pub style: StyleSpec,
    pub reference_ids: Vec<String>,
    pub pack_approval_required: bool,
    pub approved_by: Option<String>,
    pub approved_at_ms: Option<i64>,
    pub approved_revision: Option<i64>,
    pub members: Vec<PackMember>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug)]
pub struct PackMember {
    pub member_id: String,
    pub pack_id: String,
    pub position: usize,
    pub capability: TaskCapability,
    pub prompt: String,
    pub required: bool,
    pub depends_on: Vec<String>,
    pub optional_depends_on: Vec<String>,
    pub style_override: BTreeMap<String, String>,
    pub member_state: MemberState,
    pub job_id: Option<String>,
    pub attempts: u32,
    pub max_attempts: u32,
    pub approval_required: bool,
    pub approved_by: Option<String>,
    pub approved_at_ms: Option<i64>,
    pub approved_revision: Option<i64>,
    pub output_asset_id: Option<String>,
    pub error_kind: Option<FailureKind>,
    pub error_detail: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

fn json_list(values: &[String]) -> String {
    serde_json::to_string(values).unwrap_or_else(|_| "[]".into())
}

fn parse_list(value: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(value).unwrap_or_default()
}

fn parse_map(value: &str) -> BTreeMap<String, String> {
    serde_json::from_str::<BTreeMap<String, String>>(value).unwrap_or_default()
}

/// Canonical effective member input: pack style values merged with the
/// member override (member wins on soft keys, hard contradictions were
/// already rejected at plan time), rendered deterministically ahead of the
/// member prompt so provenance can re-derive it.
pub fn effective_input(pack: &PackPlan, member: &PackMember) -> Result<String, PackError> {
    let merged = pack.style.merge(&member.style_override)?;
    let mut prefix: Vec<String> = merged
        .iter()
        .map(|(key, value)| format!("{key}: {value}"))
        .collect();
    prefix.sort();
    if prefix.is_empty() {
        Ok(member.prompt.clone())
    } else {
        Ok(format!("{}\n{}", prefix.join("; "), member.prompt))
    }
}

/// Plan a pack from a user specification: validate everything up front,
/// then persist the pack and its members atomically. Members start
/// `Planned` (or `AwaitingApproval` when they individually require it);
/// the pack starts `Planned` (or `AwaitingApproval` when pack approval is
/// required).
pub fn plan_pack(project: &ProjectState, spec: &PackSpec) -> Result<PackPlan, PackError> {
    require_owner(project, "plan_pack")?;
    validate_specs(spec)?;
    if project.with_db(|db| {
        db.query_row(
            "SELECT COUNT(*) FROM pack_plans WHERE pack_id=?1",
            rusqlite::params![spec.pack_id],
            |row| row.get::<_, i64>(0),
        )
    })? > 0
    {
        return Err(PackError(format!(
            "pack '{}' already exists; revise it instead of re-planning",
            spec.pack_id
        )));
    }
    let now = now_ms();
    let pack_state = if spec.pack_approval_required {
        PackState::AwaitingApproval
    } else {
        PackState::Planned
    };
    let style_json = serde_json::to_string(&spec.style.values).unwrap_or_else(|_| "{}".into());
    let hard_json = serde_json::to_string(&spec.style.hard.iter().collect::<Vec<_>>())
        .unwrap_or_else(|_| "[]".into());
    let inserted = project.with_db(|db| {
        let tx = db.transaction()?;
        let inserted = tx.execute(
            &format!("INSERT INTO pack_plans (pack_id, project_id, goal, state, revision, style_json, hard_constraints_json, reference_ids_json, pack_approval_required, cancelled, created_at_ms, updated_at_ms) SELECT ?1,?2,?3,?4,1,?5,?6,?7,?8,0,?9,?9 WHERE (SELECT epoch FROM project_fence WHERE id = 1) = ?"),
            rusqlite::params![
                spec.pack_id,
                project.manifest.project_id,
                spec.goal,
                pack_state.as_str(),
                style_json,
                hard_json,
                json_list(&spec.reference_ids),
                if spec.pack_approval_required { 1 } else { 0 },
                now,
                fence_epoch(project),
            ],
        )?;
        for (position, member) in spec.members.iter().enumerate() {
            let member_state = if member.approval_required {
                MemberState::AwaitingApproval
            } else {
                MemberState::Planned
            };
            tx.execute(
                &format!("INSERT INTO pack_members (member_id, pack_id, position, capability, prompt, required, depends_on_json, optional_depends_on_json, style_override_json, member_state, attempts, max_attempts, approval_required, created_at_ms, updated_at_ms) SELECT ?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,0,?11,?12,?13,?13 WHERE (SELECT epoch FROM project_fence WHERE id = 1) = ?"),
                rusqlite::params![
                    member.member_id,
                    spec.pack_id,
                    position as i64,
                    member.capability,
                    member.prompt,
                    if member.required { 1 } else { 0 },
                    json_list(&member.depends_on),
                    json_list(&member.optional_depends_on),
                    serde_json::to_string(&member.style_override).unwrap_or_else(|_| "{}".into()),
                    member_state.as_str(),
                    member.max_attempts.unwrap_or(2) as i64,
                    if member.approval_required { 1 } else { 0 },
                    now,
                    fence_epoch(project),
                ],
            )?;
        }
        tx.commit()?;
        Ok(inserted)
    })?;
    if inserted != 1 {
        return Err(PackError(
            "project ownership was taken over before the pack plan was written; nothing was created"
                .into(),
        ));
    }
    load_pack(project, &spec.pack_id)?
        .ok_or_else(|| PackError(format!("pack '{}' vanished after planning", spec.pack_id)))
}

fn member_from_row(pack_id: &str, row: &rusqlite::Row<'_>) -> rusqlite::Result<PackMember> {
    let capability: String = row.get("capability")?;
    let state: String = row.get("member_state")?;
    let error_kind: Option<String> = row.get("error_kind")?;
    let style_override: String = row.get("style_override_json")?;
    let depends_on: String = row.get("depends_on_json")?;
    let optional: String = row.get("optional_depends_on_json")?;
    Ok(PackMember {
        member_id: row.get("member_id")?,
        pack_id: pack_id.to_string(),
        position: row.get::<_, i64>("position")?.max(0) as usize,
        capability: TaskCapability::parse(&capability).unwrap_or(TaskCapability::Planning),
        prompt: row.get("prompt")?,
        required: row.get::<_, i64>("required")? != 0,
        depends_on: parse_list(&depends_on),
        optional_depends_on: parse_list(&optional),
        style_override: parse_map(&style_override),
        member_state: MemberState::parse(&state).unwrap_or(MemberState::Planned),
        job_id: row.get("job_id")?,
        attempts: row.get::<_, i64>("attempts")?.max(0) as u32,
        max_attempts: row.get::<_, i64>("max_attempts")?.max(1) as u32,
        approval_required: row.get::<_, i64>("approval_required")? != 0,
        approved_by: row.get("approved_by")?,
        approved_at_ms: row.get("approved_at_ms")?,
        approved_revision: row.get("approved_revision")?,
        output_asset_id: row.get("output_asset_id")?,
        error_kind: error_kind.as_deref().and_then(FailureKind::parse),
        error_detail: row.get("error_detail")?,
        created_at_ms: row.get("created_at_ms")?,
        updated_at_ms: row.get("updated_at_ms")?,
    })
}

/// Load a pack with its members (ordered by position). Refuses packs that
/// belong to another project — ids alone never prove ownership.
pub fn load_pack(project: &ProjectState, pack_id: &str) -> Result<Option<PackPlan>, PackError> {
    let pack_id = pack_id.to_string();
    let loaded = project.with_db(|db| {
        let mut statement = db.prepare("SELECT * FROM pack_plans WHERE pack_id=?1")?;
        let mut rows = statement.query(rusqlite::params![pack_id])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let state: String = row.get("state")?;
        let style_json: String = row.get("style_json")?;
        let hard_json: String = row.get("hard_constraints_json")?;
        let refs_json: String = row.get("reference_ids_json")?;
        let hard: BTreeSet<String> = serde_json::from_str::<Vec<String>>(&hard_json)
            .unwrap_or_default()
            .into_iter()
            .collect();
        let mut members = Vec::new();
        {
            let mut mstmt =
                db.prepare("SELECT * FROM pack_members WHERE pack_id=?1 ORDER BY position ASC")?;
            let mut mrows = mstmt.query(rusqlite::params![row.get::<_, String>("pack_id")?])?;
            while let Some(mrow) = mrows.next()? {
                members.push(member_from_row(&pack_id, mrow)?);
            }
        }
        Ok(Some(PackPlan {
            pack_id: row.get("pack_id")?,
            project_id: row.get("project_id")?,
            goal: row.get("goal")?,
            state: PackState::parse(&state).unwrap_or(PackState::Planned),
            revision: row.get("revision")?,
            style: StyleSpec {
                values: parse_map(&style_json),
                hard,
            },
            reference_ids: parse_list(&refs_json),
            pack_approval_required: row.get::<_, i64>("pack_approval_required")? != 0,
            approved_by: row.get("approved_by")?,
            approved_at_ms: row.get("approved_at_ms")?,
            approved_revision: row.get("approved_revision")?,
            members,
            created_at_ms: row.get("created_at_ms")?,
            updated_at_ms: row.get("updated_at_ms")?,
        }))
    })?;
    if let Some(ref pack) = loaded
        && pack.project_id != project.manifest.project_id
    {
        return Err(PackError(format!(
            "pack {pack_id} does not belong to this project"
        )));
    }
    Ok(loaded)
}

/// Persist a derived pack state with compare-and-swap on (state, revision).
/// Returns true when this call won the write. Revision and approval columns
/// are owned by the revise/approve paths and are never rewritten here, so a
/// concurrent revision bump or approval can neither be clobbered nor cause
/// a stale derived state to overwrite it: the loser reloads and converges.
/// Member rows are NEVER rewritten here: every member mutation goes through
/// its own conditional SQL, so a refresh can never clobber a concurrent
/// member transition with a stale snapshot either.
fn persist_derived_pack_state(
    project: &ProjectState,
    pack_id: &str,
    from_state: PackState,
    from_revision: i64,
    next: PackState,
) -> Result<bool, PackError> {
    let changed = project.with_db(|db| {
        db.execute(
            &format!("UPDATE pack_plans SET state=?1, updated_at_ms=?2 WHERE pack_id=?3 AND state=?4 AND revision=?5{FENCE}"),
            rusqlite::params![next.as_str(), now_ms(), pack_id, from_state.as_str(), from_revision, fence_epoch(project)],
        )
    })?;
    // A zero-row derived-state write is normally a lost CAS the caller converges
    // on by reloading. Under a superseded epoch it must not converge: nothing
    // this session derives can be written again.
    reject_stale_write(project, changed, "the pack state refresh")?;
    Ok(changed == 1)
}

/// Derive the pack state from persisted member states. Truthful by
/// construction: `Completed` requires every required member completed
/// (with output — checked by validation, not here); `Failed` means a
/// required member failed/cancelled with nothing dispatchable left.
///
/// `approval_pending` (pack approval required but never granted at this
/// revision) holds the pack at `AwaitingApproval` while nothing is
/// actually executing — planned members alone never read as `Running`.
/// In-flight `Running` work continues honestly under its own label.
fn derive_pack_state(
    members: &[PackMember],
    current: PackState,
    approval_pending: bool,
) -> PackState {
    if current == PackState::Cancelled {
        return PackState::Cancelled;
    }
    let required: Vec<&PackMember> = members.iter().filter(|m| m.required).collect();
    let any_active = members.iter().any(|m| {
        matches!(
            m.member_state,
            MemberState::Running | MemberState::Ready | MemberState::Planned
        )
    });
    let any_approval = members
        .iter()
        .any(|m| matches!(m.member_state, MemberState::AwaitingApproval));
    let required_failed = required
        .iter()
        .any(|m| matches!(m.member_state, MemberState::Failed | MemberState::Cancelled));
    let required_blocked = required
        .iter()
        .any(|m| m.member_state == MemberState::Blocked);
    let all_required_done = !required.is_empty()
        && required
            .iter()
            .all(|m| m.member_state == MemberState::Completed);
    let all_done = !members.is_empty()
        && members
            .iter()
            .all(|m| m.member_state == MemberState::Completed);
    if all_done {
        return PackState::Completed;
    }
    if all_required_done {
        // Required work is done; what remains is optional fallout or an
        // idle optional member. Settle partial only when nothing can
        // still run.
        if !any_active {
            return PackState::PartiallyComplete;
        }
        return PackState::Running;
    }
    if required_failed && !any_active {
        return PackState::Failed;
    }
    let any_running = members
        .iter()
        .any(|m| m.member_state == MemberState::Running);
    let any_ready = members.iter().any(|m| m.member_state == MemberState::Ready);
    // A re-armed approval gate (revision bumped, unapproved) holds the
    // pack at `AwaitingApproval` unless authorized `Ready` or in-flight
    // `Running` work is in motion — those keep the `Running` label while
    // the driver's dispatch-time gates block new work until re-approval.
    if approval_pending && !any_running && !any_ready {
        return PackState::AwaitingApproval;
    }
    if any_active {
        return PackState::Running;
    }
    if any_approval {
        return PackState::AwaitingApproval;
    }
    if approval_pending {
        return PackState::AwaitingApproval;
    }
    if required_blocked {
        return PackState::Blocked;
    }
    // No active work, no approvals pending, required work neither done
    // nor failed: members sit blocked on something terminal.
    if members
        .iter()
        .any(|m| m.member_state == MemberState::Blocked)
    {
        return PackState::Blocked;
    }
    current
}

fn refresh_pack_state(project: &ProjectState, pack_id: &str) -> Result<PackPlan, PackError> {
    // Bounded convergence: a concurrent terminal move (cancel), revision
    // bump, or approval between the load and the write loses the CAS and
    // re-derives from the new truth instead of erroring or overwriting it.
    for _ in 0..3 {
        let pack =
            load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
        let approval_pending =
            pack.pack_approval_required && pack.approved_revision != Some(pack.revision);
        let next = derive_pack_state(&pack.members, pack.state, approval_pending);
        if next == pack.state {
            return Ok(pack);
        }
        if !pack_transition_allowed(pack.state, next) {
            // The ground may have moved under the derivation (a concurrent
            // cancel/settle changed the persisted state after this load).
            // Re-read: converge when the state moved, error only when the
            // transition is illegal from the unchanged truth (a genuine bug).
            let fresh = load_pack(project, pack_id)?
                .ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
            if fresh.state != pack.state || fresh.revision != pack.revision {
                continue;
            }
            return Err(PackError(format!(
                "illegal derived pack transition {} -> {}",
                pack.state.as_str(),
                next.as_str()
            )));
        }
        if persist_derived_pack_state(project, pack_id, pack.state, pack.revision, next)? {
            return load_pack(project, pack_id)?
                .ok_or_else(|| PackError(format!("no pack {pack_id}")));
        }
        // Lost the write race: loop reloads the winner's truth and re-derives.
    }
    // Contention settled by a concurrent writer; report its truth. The next
    // driver pass re-derives if further movement is still required.
    load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))
}

// ── Approvals ──────────────────────────────────────────────────────────────

/// Approve the pack plan at its current revision. Idempotent for the same
/// revision; a revision change requires a fresh approval.
pub fn approve_pack(
    project: &ProjectState,
    pack_id: &str,
    approver: &str,
) -> Result<PackPlan, PackError> {
    require_owner(project, "approve_pack")?;
    let approver = approver.trim();
    if approver.is_empty() {
        return Err(PackError("approver is required".into()));
    }
    let pack =
        load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
    if pack.state == PackState::Cancelled
        || pack.state == PackState::Completed
        || pack.state == PackState::Failed
    {
        return Err(PackError(format!(
            "pack is {}, not approvable",
            pack.state.as_str()
        )));
    }
    if pack.approved_revision == Some(pack.revision) && pack.approved_by.is_some() {
        return Ok(pack);
    }
    // Stamp the revision this approval reviewed, guarded by it: a
    // concurrent revise_member bumps the revision first, so stamping the
    // live `revision` here could approve content the approver never saw.
    // A lost revision race fails loudly (or converges when the approval
    // already landed at the live revision) instead of blessing unseen
    // inputs. Terminal settlement is guarded the same way.
    let changed = project.with_db(|db| {
        db.execute(
            &format!("UPDATE pack_plans SET approved_by=?1, approved_at_ms=?2, approved_revision=?3, state=CASE WHEN state='awaiting_approval' THEN 'ready' ELSE state END, updated_at_ms=?2 WHERE pack_id=?4 AND revision=?3 AND state NOT IN ('completed','failed','cancelled'){FENCE}"),
            rusqlite::params![approver, now_ms(), pack.revision, pack_id, fence_epoch(project)],
        )
    })?;
    if changed != 1 {
        reject_stale_write(project, changed, "the pack approval")?;
        // Lost a race: reload and report the truth. An approval that landed
        // at the live revision is convergent idempotence, not a failure.
        let pack =
            load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
        if pack.approved_revision == Some(pack.revision) && pack.approved_by.is_some() {
            return Ok(pack);
        }
        return Err(PackError(format!(
            "pack {pack_id} is {}, not approvable",
            pack.state.as_str()
        )));
    }
    // Release members that were only waiting on the pack gate: pack-gated
    // members sit `Planned`, so move them to `Ready` only when the pack no
    // longer requires approval (pack approval covers the plan, not
    // member-level gates — members with their own approval_required stay).
    let released = project.with_db(|db| {
        db.execute(
            &format!("UPDATE pack_members SET member_state='ready', updated_at_ms=?1 WHERE pack_id=?2 AND member_state='planned' AND approval_required=0{FENCE}"),
            rusqlite::params![now_ms(), pack_id, fence_epoch(project)],
        )
    })?;
    // Zero released members is an ordinary no-op (nothing was gated); a released
    // write refused by the fence is not.
    reject_stale_write(project, released, "the pack approval")?;
    refresh_pack_state(project, pack_id)
}

/// Approve one member at the pack's current revision.
pub fn approve_member(
    project: &ProjectState,
    pack_id: &str,
    member_id: &str,
    approver: &str,
) -> Result<PackPlan, PackError> {
    require_owner(project, "approve_member")?;
    let approver = approver.trim();
    if approver.is_empty() {
        return Err(PackError("approver is required".into()));
    }
    let pack =
        load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
    let member = pack
        .members
        .iter()
        .find(|m| m.member_id == member_id)
        .ok_or_else(|| PackError(format!("{member_id} is not part of pack {pack_id}")))?;
    if member.member_state == MemberState::Completed {
        // Approving completed work is fabrication surface: refuse.
        if member.approved_by.is_some() {
            return Ok(pack);
        }
        return Err(PackError(format!(
            "{member_id} is completed and was never approved"
        )));
    }
    if member.member_state == MemberState::Cancelled {
        return Err(PackError(format!("{member_id} is cancelled")));
    }
    if pack.state == PackState::Cancelled {
        return Err(PackError("pack is cancelled; approvals are refused".into()));
    }
    if member.approved_revision == Some(pack.revision) && member.approved_by.is_some() {
        return Ok(pack);
    }
    // Stamp the reviewed revision, guarded by it: without the plan-revision
    // predicate a concurrent revise_member could land first and this write
    // would leave a live-looking approval on content the approver never
    // saw. Terminal members are guarded the same way.
    let changed = project.with_db(|db| {
        db.execute(
            &format!("UPDATE pack_members SET approved_by=?1, approved_at_ms=?2, approved_revision=?3, member_state=CASE WHEN member_state='awaiting_approval' THEN 'ready' ELSE member_state END, updated_at_ms=?2 WHERE member_id=?4 AND pack_id=?5 AND member_state NOT IN ('completed','cancelled') AND (SELECT revision FROM pack_plans WHERE pack_id=?5) = ?3{FENCE}"),
            rusqlite::params![approver, now_ms(), pack.revision, member_id, pack_id, fence_epoch(project)],
        )
    })?;
    if changed != 1 {
        reject_stale_write(project, changed, "the member approval")?;
        let pack =
            load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
        if let Some(member) = pack.members.iter().find(|m| m.member_id == member_id)
            && member.approved_revision == Some(pack.revision)
            && member.approved_by.is_some()
        {
            return Ok(pack);
        }
        return Err(PackError(format!(
            "member {member_id} could not be approved (left the approvable state concurrently)"
        )));
    }
    refresh_pack_state(project, pack_id)
}

/// Revise a member's prompt/style/dependencies. Bumps the pack revision
/// and invalidates pack + affected member approvals (the new revision has
/// no approvals yet). Never silently modifies approved content: the bump
/// is the invalidation.
pub fn revise_member(
    project: &ProjectState,
    pack_id: &str,
    member_id: &str,
    prompt: Option<&str>,
    style_override: Option<BTreeMap<String, String>>,
    depends_on: Option<Vec<String>>,
) -> Result<PackPlan, PackError> {
    require_owner(project, "revise_member")?;
    let mut pack =
        load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
    if pack.state.is_terminal() {
        return Err(PackError(format!(
            "pack is {}, not revisable",
            pack.state.as_str()
        )));
    }
    let index = pack
        .members
        .iter()
        .position(|m| m.member_id == member_id)
        .ok_or_else(|| PackError(format!("{member_id} is not part of pack {pack_id}")))?;
    if pack.members[index].member_state == MemberState::Completed {
        return Err(PackError(format!(
            "{member_id} is completed; revision requires an explicit regeneration operation"
        )));
    }
    if pack.members[index].member_state == MemberState::Running {
        return Err(PackError(format!(
            "{member_id} has a live linked job; cancel it before revising"
        )));
    }
    if let Some(prompt) = prompt {
        if prompt.trim().is_empty() || prompt.len() > 2000 {
            return Err(PackError(
                "revised prompt must be non-empty (<=2000 chars)".into(),
            ));
        }
        pack.members[index].prompt = prompt.to_string();
    }
    if let Some(style) = style_override {
        pack.members[index].style_override = style;
    }
    if let Some(deps) = depends_on {
        if deps.contains(&member_id.to_string()) {
            return Err(PackError(format!("member '{member_id}' depends on itself")));
        }
        for dep in &deps {
            if !pack.members.iter().any(|m| &m.member_id == dep) {
                return Err(PackError(format!(
                    "member '{member_id}' depends on unknown member '{dep}'"
                )));
            }
        }
        pack.members[index].depends_on = deps;
    }
    // Re-validate the whole DAG (cycles, hard constraints) before writing.
    let spec_style = pack.style.clone();
    spec_style.merge(&pack.members[index].style_override)?;
    assert_no_required_cycle(&pack.members)?;
    let now = now_ms();
    let expected_revision = pack.revision;
    let new_revision = pack.revision + 1;
    let member = &pack.members[index];
    // Guard the revision inside the same transaction: a concurrent
    // revision wins, the loser fails loudly instead of silently
    // superseding its inputs (the transaction rolls back). Genuine
    // database failures keep their own error.
    let revised: Result<(), PackError> = project.with_db(|db| {
        let tx = db.transaction()?;
        let bumped = tx.execute(
            &format!("UPDATE pack_plans SET revision=?1, approved_by=NULL, approved_at_ms=NULL, approved_revision=NULL, updated_at_ms=?2 WHERE pack_id=?3 AND revision=?4{FENCE}"),
            rusqlite::params![new_revision, now, pack_id, expected_revision, fence_epoch(project)],
        )?;
        if bumped != 1 {
            // Classify through this transaction: the fence row cannot move while
            // the transaction holds the write lock, so a moved epoch is a real
            // takeover, not a timing artifact.
            let live: bool = tx.query_row(
                "SELECT COALESCE((SELECT epoch FROM project_fence WHERE id = 1), -1) = ?1",
                rusqlite::params![fence_epoch(project)],
                |row| row.get(0),
            )?;
            if !live {
                return Ok(Err(stale_owner_error("the member revision")));
            }
            return Ok(Err(PackError(format!(
                "pack {pack_id} was revised concurrently; reload and retry the revision"
            ))));
        }
        // Guard the revision write: a member claimed for dispatch (Running)
        // or settled (Completed/Cancelled) between the check and this
        // transaction must fail loudly instead of having its inputs swapped
        // under a live job. The transaction rolls back on this path.
        let member_rows = tx.execute(
            &format!("UPDATE pack_members SET prompt=?1, style_override_json=?2, depends_on_json=?3, approved_by=NULL, approved_at_ms=NULL, approved_revision=NULL, member_state=CASE WHEN member_state='ready' THEN 'planned' ELSE member_state END, updated_at_ms=?4 WHERE member_id=?5 AND pack_id=?6 AND member_state NOT IN ('completed','running','cancelled'){FENCE}"),
            rusqlite::params![
                member.prompt,
                serde_json::to_string(&member.style_override).unwrap_or_else(|_| "{}".into()),
                json_list(&member.depends_on),
                now,
                member_id,
                pack_id,
                fence_epoch(project),
            ],
        )?;
        if member_rows != 1 {
            let live: bool = tx.query_row(
                "SELECT COALESCE((SELECT epoch FROM project_fence WHERE id = 1), -1) = ?1",
                rusqlite::params![fence_epoch(project)],
                |row| row.get(0),
            )?;
            if !live {
                return Ok(Err(stale_owner_error("the member revision")));
            }
            return Ok(Err(PackError(format!(
                "{member_id} left the revisable state concurrently; reload and retry the revision"
            ))));
        }
        tx.commit()?;
        Ok(Ok(()))
    })?;
    revised?;
    // Dependents that already completed on the OLD inputs stay completed:
    // invalidation of downstream outputs is an explicit policy decision
    // (see `invalidate_downstream`), never a silent side effect here.
    refresh_pack_state(project, pack_id)
}

fn assert_no_required_cycle(members: &[PackMember]) -> Result<(), PackError> {
    let edges: BTreeMap<&str, Vec<&str>> = members
        .iter()
        .map(|m| {
            (
                m.member_id.as_str(),
                m.depends_on.iter().map(String::as_str).collect(),
            )
        })
        .collect();
    let mut color: BTreeMap<&str, u8> = BTreeMap::new();
    fn visit<'a>(
        node: &'a str,
        edges: &BTreeMap<&'a str, Vec<&'a str>>,
        color: &mut BTreeMap<&'a str, u8>,
        stack: &mut Vec<&'a str>,
    ) -> Result<(), PackError> {
        color.insert(node, 1);
        stack.push(node);
        if let Some(deps) = edges.get(node) {
            for dep in deps {
                match color.get(dep).copied().unwrap_or(0) {
                    1 => {
                        stack.push(dep);
                        return Err(PackError(format!(
                            "dependency cycle detected: {}",
                            stack.join(" -> ")
                        )));
                    }
                    0 => visit(dep, edges, color, stack)?,
                    _ => {}
                }
            }
        }
        stack.pop();
        color.insert(node, 2);
        Ok(())
    }
    for member in members {
        if color.get(member.member_id.as_str()).copied().unwrap_or(0) == 0 {
            let mut stack = Vec::new();
            visit(member.member_id.as_str(), &edges, &mut color, &mut stack)?;
        }
    }
    Ok(())
}

/// Invalidate downstream members whose inputs depended on a revised or
/// failed member. Only members that are NOT completed, or completed
/// members explicitly named, are touched: unaffected successful members
/// are always preserved. Completed downstream members are reset to
/// `Planned` with linkage cleared ONLY when `include_completed` is set —
/// the caller (retry-of-upstream path) must opt in explicitly.
pub fn invalidate_downstream(
    project: &ProjectState,
    pack_id: &str,
    from_member_id: &str,
    include_completed: bool,
) -> Result<Vec<String>, PackError> {
    require_owner(project, "invalidate_downstream")?;
    let pack =
        load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
    if !pack.members.iter().any(|m| m.member_id == from_member_id) {
        return Err(PackError(format!(
            "{from_member_id} is not part of pack {pack_id}"
        )));
    }
    // Transitive required-dependents.
    let mut affected: Vec<String> = Vec::new();
    let mut changed = true;
    while changed {
        changed = false;
        for member in &pack.members {
            if member.member_id == *from_member_id || affected.contains(&member.member_id) {
                continue;
            }
            if member
                .depends_on
                .iter()
                .any(|dep| dep == from_member_id || affected.contains(dep))
            {
                affected.push(member.member_id.clone());
                changed = true;
            }
        }
    }
    let mut invalidated = Vec::new();
    for member_id in affected {
        let member = pack
            .members
            .iter()
            .find(|m| m.member_id == member_id)
            .cloned()
            .unwrap();
        if member.member_state == MemberState::Completed && !include_completed {
            continue;
        }
        if member.member_state.is_terminal() && member.member_state != MemberState::Completed {
            continue;
        }
        let reset = project.with_db(|db| {
            db.execute(
                &format!("UPDATE pack_members SET member_state='planned', job_id=NULL, output_asset_id=NULL, error_kind=NULL, error_detail=NULL, approved_by=NULL, approved_at_ms=NULL, approved_revision=NULL, updated_at_ms=?1 WHERE member_id=?2 AND pack_id=?3{FENCE}"),
                rusqlite::params![now_ms(), member_id, pack_id, fence_epoch(project)],
            )
        })?;
        // Never report an invalidated member list this session could not write.
        reject_stale_write(project, reset, "the downstream invalidation")?;
        invalidated.push(member_id);
    }
    refresh_pack_state(project, pack_id)?;
    Ok(invalidated)
}

// ── Dispatch context ───────────────────────────────────────────────────────

pub struct PackDispatchContext<'a> {
    pub registry: &'a crate::providers::ProviderRegistry,
    pub snapshot: &'a crate::hardware::HardwareSnapshot,
    pub image_config: &'a crate::image_generation::ImageProviderConfig,
    pub blender_manual_executable: Option<std::path::PathBuf>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct PackAdvanceOutcome {
    pub pack_id: String,
    pub dispatched: Vec<String>,
    pub deferred: Vec<(String, String)>,
    pub synced: usize,
    pub retried: Vec<String>,
    /// Members that reached a terminal failure during this pass, with
    /// the honest reason (budget exhausted or linkage failed closed).
    pub failed: Vec<(String, String)>,
    pub pack_state: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum MemberClaim {
    Won { job_id: String, attempt: u32 },
    AlreadyLinked { job_id: String },
    Ineligible { state: String },
}

/// Claim a member for dispatch, exactly once per attempt. Mirrors the G1
/// claim discipline: fresh dispatch from `Ready`+no linkage, retry
/// dispatch from `Ready`+verified old linkage (authorized by
/// [`authorize_pack_retries`]), same-transaction budget check, attempt
/// minted only inside the winning UPDATE.
/// The validated output asset of a completed member job, if the job
/// registered one. Reads the canonical provenance (`generating_job_id`)
/// and confirms the asset row still exists in THIS project: a dangling
/// reference resolves to nothing, a foreign asset to nothing.
fn member_output_asset(
    project: &ProjectState,
    pack_id: &str,
    member_id: &str,
) -> Result<Option<String>, PackError> {
    let pack =
        load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
    let member = pack
        .members
        .iter()
        .find(|m| m.member_id == member_id)
        .ok_or_else(|| PackError(format!("{member_id} is not part of pack {pack_id}")))?;
    let Some(job_id) = member.job_id.as_deref() else {
        return Ok(None);
    };
    let found: Option<(String, String)> = project.with_db(|db| {
        let asset_id: Option<String> = db
            .query_row(
                "SELECT asset_id FROM asset_provenance WHERE generating_job_id=?1 LIMIT 1",
                rusqlite::params![job_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(asset_id) = asset_id else {
            return Ok(None);
        };
        let row: Option<(String, String)> = db
            .query_row(
                "SELECT asset_id, project_id FROM assets WHERE asset_id=?1",
                rusqlite::params![asset_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        Ok(row)
    })?;
    let Some((asset_id, owner)) = found else {
        return Ok(None);
    };
    if owner != project.manifest.project_id {
        return Ok(None);
    }
    Ok(Some(asset_id))
}

/// Block every required dependent (transitively) of a terminally failed
/// or cancelled member. Dependents become `Blocked` — never silently
/// `Failed` — and keep their linkage for forensics. Optional dependents
/// of an optional failure are never touched.
fn block_required_dependents(
    project: &ProjectState,
    pack_id: &str,
    member_id: &str,
    kind: &FailureKind,
    detail: &str,
) -> Result<(), PackError> {
    let pack =
        load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
    let is_optional_origin = pack
        .members
        .iter()
        .find(|m| m.member_id == member_id)
        .map(|m| !m.required)
        .unwrap_or(false);
    // Cascade transitively: a dependent of a blocked member blocks too.
    let mut blocked_any = true;
    while blocked_any {
        blocked_any = false;
        let pack_now =
            load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
        let blocked_ids: Vec<String> = pack_now
            .members
            .iter()
            .filter(|m| {
                matches!(
                    m.member_state,
                    MemberState::Failed | MemberState::Cancelled | MemberState::Blocked
                )
            })
            .map(|m| m.member_id.clone())
            .collect();
        if blocked_ids.is_empty() {
            break;
        }
        for member in &pack_now.members {
            if member.member_state.is_terminal() || member.member_state == MemberState::Blocked {
                continue;
            }
            let hit_required = member
                .depends_on
                .iter()
                .any(|dep| blocked_ids.contains(dep));
            if !hit_required {
                continue;
            }
            // An optional failure never blocks an optional dependent.
            if is_optional_origin && !member.required {
                continue;
            }
            let changed = project.with_db(|db| {
                db.execute(
                    &format!("UPDATE pack_members SET member_state='blocked', error_kind='upstream_failed', error_detail=?1, updated_at_ms=?2 WHERE member_id=?3 AND pack_id=?4 AND member_state NOT IN ('completed','failed','cancelled','blocked'){FENCE}"),
                    rusqlite::params![format!("blocked by {} ({}): {}", member_id, kind.as_str(), detail), now_ms(), member.member_id, pack_id, fence_epoch(project)],
                )
            })?;
            reject_stale_write(project, changed, "the dependent blocking")?;
            if changed == 1 {
                blocked_any = true;
            }
        }
    }
    refresh_pack_state(project, pack_id)?;
    Ok(())
}

fn claim_member_for_dispatch(
    project: &ProjectState,
    pack_id: &str,
    member_id: &str,
    expected_old_job_id: Option<&str>,
    expected_revision: i64,
) -> Result<MemberClaim, PackError> {
    let now = now_ms();
    let claim = project.with_db(|db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // Revision fence: the dispatch input was built from this revision.
        // A concurrent revise_member bumps the revision and invalidates
        // approvals; claiming on stale inputs would create a job from
        // superseded content. Lose loudly instead — the next driver pass
        // rebuilds the input from the live revision.
        let live_revision: Option<i64> = tx
            .query_row(
                "SELECT revision FROM pack_plans WHERE pack_id=?1",
                rusqlite::params![pack_id],
                |row| row.get(0),
            )
            .optional()?;
        if live_revision != Some(expected_revision) {
            tx.commit()?;
            return Ok(MemberClaim::Ineligible {
                state: "revised-concurrently".to_string(),
            });
        }
        let row: Option<(String, Option<String>, i64, i64)> = tx
            .query_row(
                "SELECT member_state, job_id, attempts, max_attempts FROM pack_members WHERE member_id=?1 AND pack_id=?2",
                rusqlite::params![member_id, pack_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let Some((state, linked_job_id, attempts, max_attempts)) = row else {
            return Ok(MemberClaim::Ineligible { state: "missing".to_string() });
        };
        // Fresh dispatch: Planned or Ready with no linkage.
        if linked_job_id.is_none()
            && (state == MemberState::Planned.as_str() || state == MemberState::Ready.as_str())
        {
            if attempts >= max_attempts {
                tx.commit()?;
                return Ok(MemberClaim::Ineligible { state: "budget-exhausted".to_string() });
            }
            let attempt = attempts.max(0) + 1;
            let job_id = pack_attempt_job_id(pack_id, member_id, attempt as u32);
            let changed = tx.execute(
                &format!("UPDATE pack_members SET member_state='running', job_id=?1, attempts=?2, updated_at_ms=?3 WHERE member_id=?4 AND pack_id=?5 AND job_id IS NULL AND attempts < max_attempts AND member_state IN ('planned','ready'){FENCE}"),
                rusqlite::params![job_id, attempt, now, member_id, pack_id, fence_epoch(project)],
            )?;
            let live: bool = tx.query_row(
                "SELECT COALESCE((SELECT epoch FROM project_fence WHERE id = 1), -1) = ?1",
                rusqlite::params![fence_epoch(project)],
                |row| row.get(0),
            )?;
            tx.commit()?;
            if changed == 1 {
                return Ok(MemberClaim::Won { job_id, attempt: attempt as u32 });
            }
            if !live {
                return Ok(MemberClaim::Ineligible { state: "stale-owner".to_string() });
            }
            return Ok(MemberClaim::Ineligible { state: "contended".to_string() });
        }
        // Retry dispatch: Ready with the previously linked job, verified
        // terminal in the SAME transaction; a live job is never overwritten.
        if state == MemberState::Ready.as_str() {
            let Some(expected_old) = expected_old_job_id else {
                return Ok(MemberClaim::Ineligible { state: "unverified-retry".to_string() });
            };
            let old_matches = linked_job_id
                .as_deref()
                .is_none_or(|linked| linked == expected_old);
            if !old_matches {
                return Ok(MemberClaim::Ineligible { state: "conflicting-linkage".to_string() });
            }
            if let Some(old_id) = linked_job_id.as_deref() {
                let old_status: Option<String> = tx
                    .query_row(
                        "SELECT status FROM jobs WHERE job_id=?1",
                        rusqlite::params![old_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                match old_status.as_deref() {
                    Some("completed") | Some("failed") | Some("cancelled") | None => {}
                    Some(other) => {
                        return Ok(MemberClaim::Ineligible { state: format!("old-job-{other}") });
                    }
                }
            }
            let attempt = attempts.max(0) + 1;
            let job_id = pack_attempt_job_id(pack_id, member_id, attempt as u32);
            let changed = tx.execute(
                &format!("UPDATE pack_members SET member_state='running', job_id=?1, attempts=?2, error_kind=NULL, error_detail=NULL, updated_at_ms=?3 WHERE member_id=?4 AND pack_id=?5 AND member_state='ready' AND (job_id IS NULL OR job_id=?6){FENCE}"),
                rusqlite::params![job_id, attempt, now, member_id, pack_id, expected_old, fence_epoch(project)],
            )?;
            let live: bool = tx.query_row(
                "SELECT COALESCE((SELECT epoch FROM project_fence WHERE id = 1), -1) = ?1",
                rusqlite::params![fence_epoch(project)],
                |row| row.get(0),
            )?;
            tx.commit()?;
            if changed == 1 {
                return Ok(MemberClaim::Won { job_id, attempt: attempt as u32 });
            }
            if !live {
                return Ok(MemberClaim::Ineligible { state: "stale-owner".to_string() });
            }
            return Ok(MemberClaim::Ineligible { state: "contended".to_string() });
        }
        if let Some(linked) = linked_job_id
            && state == MemberState::Running.as_str()
        {
            return Ok(MemberClaim::AlreadyLinked { job_id: linked });
        }
        Ok(MemberClaim::Ineligible { state: state.to_string() })
    })?;
    if matches!(&claim, MemberClaim::Ineligible { state } if state == "stale-owner") {
        return Err(PackError(
            "project ownership was taken over before the member claim; nothing was written".into(),
        ));
    }
    Ok(claim)
}

// ── Synchronization ────────────────────────────────────────────────────────

/// Observe linked job rows into member states. Never fabricates: unknown
/// job states leave the member untouched, terminal members never reopen,
/// a `Failed` member waits for an explicit retry.
fn synchronize_members(project: &ProjectState, pack_id: &str) -> Result<usize, PackError> {
    let pack =
        load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
    let observed: Vec<(String, String, Option<String>, Option<String>)> =
        project.with_db(|db| {
            let mut observed = Vec::new();
            for member in &pack.members {
                let Some(job_id) = member.job_id.as_deref() else {
                    continue;
                };
                let row: Option<(String, Option<String>, Option<String>)> = db
                    .query_row(
                        "SELECT status, error_code, error_message FROM jobs WHERE job_id=?1",
                        rusqlite::params![job_id],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    )
                    .optional()?;
                if let Some((status, code, error)) = row {
                    observed.push((member.member_id.clone(), status, code, error));
                }
            }
            Ok(observed)
        })?;
    let mut synced = 0;
    let mut newly_failed: Vec<(String, FailureKind, String)> = Vec::new();
    let mut newly_completed: Vec<String> = Vec::new();
    for (member_id, status, code, error) in observed {
        let next = match status.as_str() {
            "queued" | "pending" => None, // still dispatched; Running covers it
            "running" | "leased" => None,
            "completed" | "succeeded" => Some(MemberState::Completed),
            "failed" => Some(MemberState::Failed),
            "cancelled" | "canceled" => Some(MemberState::Cancelled),
            _ => None,
        };
        let Some(next) = next else { continue };
        let pack_now =
            load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
        let Some(member) = pack_now.members.iter().find(|m| m.member_id == member_id) else {
            continue;
        };
        if member.member_state.is_terminal() {
            continue;
        }
        if member.member_state == MemberState::Failed && next != MemberState::Failed {
            continue;
        }
        if member.member_state != MemberState::Running {
            continue;
        }
        let detail = error
            .clone()
            .unwrap_or_else(|| "the job reported failure".to_string());
        let kind = classify_job_failure(code.as_deref(), error.as_deref());
        let changed = project.with_db(|db| {
            if next == MemberState::Completed {
                db.execute(
                    &format!("UPDATE pack_members SET member_state='completed', error_kind=NULL, error_detail=NULL, updated_at_ms=?1 WHERE member_id=?2 AND pack_id=?3 AND member_state='running'{FENCE}"),
                    rusqlite::params![now_ms(), member_id, pack_id, fence_epoch(project)],
                )
            } else {
                db.execute(
                    &format!("UPDATE pack_members SET member_state=?1, error_kind=?2, error_detail=?3, updated_at_ms=?4 WHERE member_id=?5 AND pack_id=?6 AND member_state='running'{FENCE}"),
                    rusqlite::params![next.as_str(), kind.as_str(), detail, now_ms(), member_id, pack_id, fence_epoch(project)],
                )
            }
        })?;
        // A refused synchronization write is reported, never counted as "nothing to do".
        reject_stale_write(project, changed, "the member synchronization")?;
        if changed == 1 {
            synced += 1;
            if next == MemberState::Failed {
                newly_failed.push((member_id, kind, detail));
            } else if next == MemberState::Completed {
                newly_completed.push(member_id);
            }
        }
    }
    // Record validated output linkage for newly completed members.
    for member_id in newly_completed {
        if let Some(asset_id) = member_output_asset(project, pack_id, &member_id)? {
            let linked = project.with_db(|db| {
                db.execute(
                    &format!("UPDATE pack_members SET output_asset_id=?1, updated_at_ms=?2 WHERE member_id=?3 AND pack_id=?4{FENCE}"),
                    rusqlite::params![asset_id, now_ms(), member_id, pack_id, fence_epoch(project)],
                )
            })?;
            reject_stale_write(project, linked, "the output linkage")?;
        }
    }
    // Failure propagation: a terminal required failure blocks required
    // dependents honestly (Blocked, never silently Failed); retryable
    // failures with budget left keep dependents pending for the retry
    // pass. Optional dependents are never blocked by an optional failure.
    for (member_id, kind, detail) in &newly_failed {
        let pack_now =
            load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
        let terminal = pack_now
            .members
            .iter()
            .find(|m| &m.member_id == member_id)
            .map(|m| !kind.is_retryable() || m.attempts >= m.max_attempts)
            .unwrap_or(true);
        if terminal {
            block_required_dependents(project, pack_id, member_id, kind, detail)?;
        }
    }
    // Parent recovery: a Blocked member whose required dependencies are
    // all genuinely completed becomes dispatchable again.
    loop {
        let pack_now =
            load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
        if pack_now.state == PackState::Cancelled {
            break;
        }
        let mut revived = false;
        for member in &pack_now.members {
            if member.member_state != MemberState::Blocked {
                continue;
            }
            let ready = member.depends_on.iter().all(|dep| {
                pack_now
                    .members
                    .iter()
                    .any(|m| &m.member_id == dep && m.member_state == MemberState::Completed)
            });
            if ready {
                let changed = project.with_db(|db| {
                    db.execute(
                        &format!("UPDATE pack_members SET member_state='planned', error_kind=NULL, error_detail=NULL, updated_at_ms=?1 WHERE member_id=?2 AND pack_id=?3 AND member_state='blocked'{FENCE}"),
                        rusqlite::params![now_ms(), member.member_id, pack_id, fence_epoch(project)],
                    )
                })?;
                reject_stale_write(project, changed, "the blocked-member revival")?;
                if changed == 1 {
                    revived = true;
                }
            }
        }
        if !revived {
            break;
        }
        synced += 1;
    }
    // Recompute the pack state from the settled members through the same
    // convergent refresh every other mutating path uses.
    refresh_pack_state(project, pack_id)?;
    Ok(synced)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum MemberTriage {
    Adopted,
    Reset,
    Failed,
}

/// Verify one member/job linkage: compatible existing row adopts, a
/// `Running` member with no row resets (same attempt re-dispatches onto
/// its deterministic id, attempt rewound — creation never happened), any
/// other ambiguity fails closed Permanent.
fn triage_member_linkage(
    project: &ProjectState,
    pack_id: &str,
    member_id: &str,
    job_id: &str,
    member_state: &str,
    capability: TaskCapability,
) -> Result<MemberTriage, PackError> {
    let row: Option<(String, String)> = project.with_db(|db| {
        db.query_row(
            "SELECT job_id, job_type FROM jobs WHERE job_id=?1",
            rusqlite::params![job_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
    })?;
    let Some((_, job_type)) = row else {
        if member_state == MemberState::Running.as_str() {
            let reset = project.with_db(|db| {
                db.execute(
                    &format!("UPDATE pack_members SET member_state='planned', job_id=NULL, attempts=CASE WHEN attempts > 0 THEN attempts - 1 ELSE 0 END, error_detail=?1, updated_at_ms=?2 WHERE member_id=?3 AND pack_id=?4 AND member_state='running' AND job_id=?5{FENCE}"),
                    rusqlite::params![
                        format!("linked job {job_id} has no row; linkage reset for re-dispatch"),
                        now_ms(),
                        member_id,
                        pack_id,
                        job_id,
                        fence_epoch(project)
                    ],
                )
            })?;
            reject_stale_write(project, reset, "the linkage reset")?;
            return Ok(MemberTriage::Reset);
        }
        let mut pack =
            load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
        if let Some(member) = pack.members.iter_mut().find(|m| m.member_id == member_id) {
            member.member_state = MemberState::Failed;
            member.error_kind = Some(FailureKind::Permanent);
            member.error_detail = Some(format!(
                "member links job {job_id} which has no row; manual reconciliation required"
            ));
            let failed = project.with_db(|db| {
                db.execute(
                    &format!("UPDATE pack_members SET member_state='failed', error_kind='permanent', error_detail=?1, updated_at_ms=?2 WHERE member_id=?3 AND pack_id=?4{FENCE}"),
                    rusqlite::params![member.error_detail.clone().unwrap_or_default(), now_ms(), member_id, pack_id, fence_epoch(project)],
                )
            })?;
            reject_stale_write(project, failed, "the linkage failure")?;
        }
        refresh_pack_state(project, pack_id)?;
        return Ok(MemberTriage::Failed);
    };
    if !pack_job_type_compatible(capability, &job_type) {
        let failed = project.with_db(|db| {
            db.execute(
                &format!("UPDATE pack_members SET member_state='failed', error_kind='invalid_input', error_detail=?1, updated_at_ms=?2 WHERE member_id=?3 AND pack_id=?4{FENCE}"),
                rusqlite::params![format!("member links job {job_id} of incompatible type {job_type}"), now_ms(), member_id, pack_id, fence_epoch(project)],
            )
        })?;
        reject_stale_write(project, failed, "the linkage failure")?;
        refresh_pack_state(project, pack_id)?;
        return Ok(MemberTriage::Failed);
    }
    Ok(MemberTriage::Adopted)
}

/// Per-pass recovery for members sync cannot move: Running members with a
/// verified linkage adopt, Running members with no row reset for
/// re-dispatch, anything ambiguous already failed closed above.
fn triage_linked_members(project: &ProjectState, pack_id: &str) -> Result<(), PackError> {
    let linked: Vec<(String, String, String, TaskCapability)> = {
        let pack =
            load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
        pack.members
            .iter()
            .filter(|m| m.job_id.is_some() && m.member_state == MemberState::Running)
            .map(|m| {
                (
                    m.member_id.clone(),
                    m.job_id.clone().unwrap_or_default(),
                    m.member_state.as_str().to_string(),
                    m.capability,
                )
            })
            .collect()
    };
    for (member_id, job_id, state, capability) in linked {
        triage_member_linkage(project, pack_id, &member_id, &job_id, &state, capability)?;
    }
    Ok(())
}

/// Adopt a member whose linkage already names a live job (claim race won
/// elsewhere, crash between claim and creation, recovery). Verifies the
/// row exists and is type-compatible; sync observes the truthful outcome.
fn reconcile_linked_member(
    project: &ProjectState,
    pack_id: &str,
    member_id: &str,
    job_id: &str,
) -> Result<MemberDispatch, PackError> {
    let pack =
        load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
    let member = pack
        .members
        .iter()
        .find(|m| m.member_id == member_id)
        .ok_or_else(|| PackError(format!("{member_id} is not part of pack {pack_id}")))?;
    let state = member.member_state.as_str().to_string();
    let capability = member.capability;
    match triage_member_linkage(project, pack_id, member_id, job_id, &state, capability)? {
        MemberTriage::Adopted => Ok(MemberDispatch::Dispatched {
            job_id: job_id.to_string(),
        }),
        MemberTriage::Reset => Ok(MemberDispatch::Deferred {
            reason: format!(
                "member {member_id} linked missing job {job_id}; linkage reset, re-dispatch converges"
            ),
        }),
        MemberTriage::Failed => Ok(MemberDispatch::Failed {
            reason: format!("member {member_id} linkage to {job_id} failed closed"),
        }),
    }
}

fn pack_job_type_compatible(capability: TaskCapability, job_type: &str) -> bool {
    capability.job_type().map(str::to_string).as_deref() == Some(job_type)
        || matches!(capability, TaskCapability::Model3d)
            && job_type == crate::hunyuan_generation::HUNYUAN_JOB_TYPE
}

fn opt_str_eq(expected: &Option<String>, actual: Option<&serde_json::Value>) -> bool {
    match (expected, actual) {
        (None, None) => true,
        (None, Some(serde_json::Value::Null)) => true,
        (Some(want), Some(serde_json::Value::String(got))) => want == got,
        _ => false,
    }
}

/// Semantic payload match: the surviving row must carry this dispatch's
/// own inputs. A concurrent twin builds the identical payload from the
/// identical inputs, so it always passes; a planted row cannot match
/// without the full input preimage and fails closed.
fn payload_matches_pack_input(input: &BuiltPackInput, job_type: &str, payload_json: &str) -> bool {
    let Ok(payload) = serde_json::from_str::<serde_json::Value>(payload_json) else {
        return false;
    };
    let Some(request) = payload.get("request") else {
        return false;
    };
    if payload
        .get("providerId")
        .and_then(serde_json::Value::as_str)
        != Some(input.provider_id.as_str())
    {
        return false;
    }
    match input.capability {
        TaskCapability::Image => {
            if job_type != crate::image_generation::IMAGE_JOB_TYPE {
                return false;
            }
            request.get("prompt").and_then(serde_json::Value::as_str) == Some(input.prompt.as_str())
                && opt_str_eq(&input.checkpoint, request.get("checkpoint"))
        }
        TaskCapability::Model3d => {
            if job_type != crate::hunyuan_generation::HUNYUAN_JOB_TYPE {
                return false;
            }
            let mode_ok = request.get("mode").and_then(serde_json::Value::as_str)
                == Some(if input.mode_is_image_to_3d {
                    "image_to_3d"
                } else {
                    "text_to_3d"
                });
            mode_ok
                && request.get("prompt").and_then(serde_json::Value::as_str)
                    == Some(input.prompt.as_str())
                && opt_str_eq(&input.source_asset_id, request.get("sourceAssetId"))
        }
        TaskCapability::Mesh => {
            if job_type != crate::jobs::MODEL3D_PROCESSING_JOB_TYPE {
                return false;
            }
            opt_str_eq(&input.source_asset_id, request.get("sourceAssetId"))
        }
        _ => false,
    }
}

#[derive(Clone, Debug)]
enum MemberInput {
    Ready(BuiltPackInput),
    Deferred(String),
}

#[derive(Clone, Debug)]
struct BuiltPackInput {
    capability: TaskCapability,
    provider_id: String,
    prompt: String,
    checkpoint: Option<String>,
    source_asset_id: Option<String>,
    mode_is_image_to_3d: bool,
}

/// Resolve what a member needs before its claim: capability-routed input
/// or a deferral reason. Pure reads — no state changes, no budget spent.
fn build_member_input(
    project: &ProjectState,
    pack: &PackPlan,
    member: &PackMember,
) -> Result<MemberInput, PackError> {
    let prompt = effective_input(pack, member)?;
    match member.capability {
        TaskCapability::Image => Ok(MemberInput::Ready(BuiltPackInput {
            capability: member.capability,
            provider_id: crate::image_generation::PROVIDER_ID.to_string(),
            prompt,
            checkpoint: None,
            source_asset_id: None,
            mode_is_image_to_3d: false,
        })),
        TaskCapability::Model3d => {
            let mut source_asset_id = None;
            let mut mode_is_image_to_3d = false;
            for dep in &member.depends_on {
                let Some(upstream) = pack.members.iter().find(|m| &m.member_id == dep) else {
                    continue;
                };
                if upstream.capability != TaskCapability::Image
                    || upstream.member_state != MemberState::Completed
                {
                    continue;
                }
                if let Some(asset_id) = upstream.output_asset_id.clone().or_else(|| {
                    member_output_asset(project, pack_id_of(pack), &upstream.member_id)
                        .ok()
                        .flatten()
                }) {
                    source_asset_id = Some(asset_id);
                    mode_is_image_to_3d = true;
                }
            }
            if !member.depends_on.is_empty() && !mode_is_image_to_3d {
                return Ok(MemberInput::Deferred(
                    "3D member depends on upstream output that has no validated asset yet"
                        .to_string(),
                ));
            }
            Ok(MemberInput::Ready(BuiltPackInput {
                capability: member.capability,
                provider_id: crate::hunyuan_generation::HUNYUAN_PROVIDER_ID.to_string(),
                prompt,
                checkpoint: None,
                source_asset_id,
                mode_is_image_to_3d,
            }))
        }
        TaskCapability::Mesh => {
            let mut source_asset_id = None;
            for dep in &member.depends_on {
                let Some(upstream) = pack.members.iter().find(|m| &m.member_id == dep) else {
                    continue;
                };
                if upstream.member_state != MemberState::Completed {
                    continue;
                }
                if let Some(asset_id) = upstream.output_asset_id.clone().or_else(|| {
                    member_output_asset(project, pack_id_of(pack), &upstream.member_id)
                        .ok()
                        .flatten()
                }) {
                    source_asset_id = Some(asset_id);
                    break;
                }
            }
            let Some(source_asset_id) = source_asset_id else {
                return Ok(MemberInput::Deferred(
                    "mesh member has no completed upstream validated output yet".to_string(),
                ));
            };
            Ok(MemberInput::Ready(BuiltPackInput {
                capability: member.capability,
                provider_id: "local.blender".to_string(),
                prompt,
                checkpoint: None,
                source_asset_id: Some(source_asset_id),
                mode_is_image_to_3d: false,
            }))
        }
        _ => Ok(MemberInput::Deferred(format!(
            "capability {} has no pack dispatch path; member defers rather than executing through an unverified route",
            member.capability.as_str()
        ))),
    }
}

fn pack_id_of(pack: &PackPlan) -> &str {
    &pack.pack_id
}

/// Create the job through its canonical creation path with the claimed
/// deterministic id. Every gate (evidence, admission, VRAM, single-flight,
/// validation) runs exactly as in dashboard creation — only the identity
/// is predetermined.
fn create_member_job(
    project: &ProjectState,
    input: &BuiltPackInput,
    job_id: &str,
    ctx: &PackDispatchContext<'_>,
) -> Result<crate::jobs::JobInfo, PackError> {
    let job_uuid = uuid::Uuid::parse_str(job_id)
        .map_err(|_| PackError(format!("claimed job id {job_id} is not a valid identity")))?;
    match input.capability {
        TaskCapability::Image => {
            let evidence = crate::provider_readiness::verify_a1111(
                ctx.image_config,
                input.checkpoint.as_deref(),
            );
            let request = crate::image_generation::ImageGenerationRequest {
                schema_version: 1,
                prompt: input.prompt.clone(),
                negative_prompt: None,
                width: 512,
                height: 512,
                seed: None,
                steps: 20,
                guidance: 7.0,
                output_count: 1,
                checkpoint: input.checkpoint.clone(),
                intent: crate::image_generation::ImageIntent::ConceptArt,
            };
            crate::jobs::create_image_generation_with_id(
                project,
                ctx.registry,
                ctx.snapshot,
                crate::jobs::CreateImageGenerationJobInput {
                    provider_id: Some(input.provider_id.clone()),
                    request,
                },
                &evidence,
                ctx.image_config,
                job_uuid,
                Some(fence_epoch(project)),
            )
            .map(|result| result.job)
            .map_err(|error| PackError(error.to_string()))
        }
        TaskCapability::Model3d => {
            let (mode, source_asset_id) = if input.mode_is_image_to_3d {
                let Some(source) = input.source_asset_id.clone() else {
                    return Err(PackError(
                        "image-to-3D dispatch without a resolved source asset".into(),
                    ));
                };
                (
                    crate::hunyuan_generation::HunyuanMode::ImageTo3d,
                    Some(source),
                )
            } else {
                (crate::hunyuan_generation::HunyuanMode::TextTo3d, None)
            };
            let request = crate::hunyuan_generation::HunyuanGenerationRequest {
                schema_version: 1,
                mode,
                prompt: input.prompt.clone(),
                negative_prompt: None,
                source_asset_id,
                profile: crate::hunyuan_generation::HUNYUAN_PROFILE_ID.to_string(),
                quality: "standard".into(),
                seed: None,
                output_format: "glb".into(),
                generate_texture: Some(true),
            };
            crate::jobs::create_hunyuan_generation_with_id(
                project,
                ctx.registry,
                ctx.snapshot,
                crate::jobs::CreateHunyuanGenerationJobInput {
                    provider_id: Some(input.provider_id.clone()),
                    request,
                },
                job_uuid,
                Some(fence_epoch(project)),
            )
            .map(|result| result.job)
            .map_err(|error| PackError(error.to_string()))
        }
        TaskCapability::Mesh => {
            let Some(source_asset_id) = input.source_asset_id.clone() else {
                return Err(PackError(
                    "mesh dispatch without a resolved source asset".into(),
                ));
            };
            crate::jobs::create_model3d_processing_with_id(
                project,
                ctx.registry,
                ctx.snapshot,
                crate::jobs::CreateModel3dProcessingJobInput {
                    schema_version: 1,
                    source_asset_id,
                    profile: "generic".into(),
                    quality: "master".into(),
                    provider_id: Some(input.provider_id.clone()),
                },
                ctx.blender_manual_executable.as_deref(),
                job_uuid,
                Some(fence_epoch(project)),
            )
            .map(|result| result.job)
            .map_err(|error| PackError(error.to_string()))
        }
        _ => Err(PackError(format!(
            "capability {} has no pack dispatch path",
            input.capability.as_str()
        ))),
    }
}

#[derive(Clone, Debug)]
enum MemberDispatch {
    Dispatched { job_id: String },
    Deferred { reason: String },
    Failed { reason: String },
}

/// Dispatch one eligible member: claim (TX1) → canonical creation with
/// the deterministic job id → verify linkage (read-only TX2).
fn dispatch_member(
    project: &ProjectState,
    pack_id: &str,
    member_id: &str,
    ctx: &PackDispatchContext<'_>,
) -> Result<MemberDispatch, PackError> {
    let pack =
        load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
    let member = pack
        .members
        .iter()
        .find(|m| m.member_id == member_id)
        .ok_or_else(|| PackError(format!("{member_id} is not part of pack {pack_id}")))?;
    let input = match build_member_input(project, &pack, member)? {
        MemberInput::Ready(input) => input,
        MemberInput::Deferred(reason) => return Ok(MemberDispatch::Deferred { reason }),
    };
    let expected_old = if member.job_id.is_some() {
        member.job_id.clone()
    } else {
        None
    };
    let claim = claim_member_for_dispatch(
        project,
        pack_id,
        member_id,
        expected_old.as_deref(),
        pack.revision,
    )?;
    let job_id = match claim {
        MemberClaim::Won { job_id, .. } => job_id,
        MemberClaim::AlreadyLinked { job_id } => {
            return reconcile_linked_member(project, pack_id, member_id, &job_id);
        }
        MemberClaim::Ineligible { state } => {
            return ineligible_member(project, pack_id, member_id, &state);
        }
    };
    let outcome = (|| -> Result<MemberDispatch, PackError> {
        let created = create_member_job(project, &input, &job_id, ctx)?;
        if created.job_id != job_id {
            return Err(PackError(format!(
                "creation returned unexpected job {}; expected the claimed identity",
                created.job_id
            )));
        }
        verify_member_linkage(project, pack_id, member_id, &job_id)?;
        Ok(MemberDispatch::Dispatched {
            job_id: job_id.clone(),
        })
    })();
    match outcome {
        Ok(done) => Ok(done),
        Err(error) => compensate_member_claim(project, pack_id, member_id, &job_id, &error, &input),
    }
}

/// A claim that did not win: a lost race defers (the winner's linkage
/// reconciles on the next pass); a spent budget fails the member so
/// required dependents block honestly.
fn ineligible_member(
    project: &ProjectState,
    pack_id: &str,
    member_id: &str,
    state: &str,
) -> Result<MemberDispatch, PackError> {
    if state == "budget-exhausted" {
        let pack =
            load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
        let detail = pack
            .members
            .iter()
            .find(|m| m.member_id == member_id)
            .and_then(|m| m.error_detail.clone())
            .unwrap_or_else(|| "dispatch budget exhausted".to_string());
        // Mark the member failed FIRST so the dependent-blocking cascade
        // observes it as terminal; blocking before the failure is recorded
        // would find nothing to propagate from.
        let failed = project.with_db(|db| {
            db.execute(
                &format!("UPDATE pack_members SET member_state='failed', error_kind='permanent', error_detail=?1, updated_at_ms=?2 WHERE member_id=?3 AND pack_id=?4{FENCE}"),
                rusqlite::params![detail, now_ms(), member_id, pack_id, fence_epoch(project)],
            )
        })?;
        if failed == 0 {
            stale_refusal(project, "the budget-exhausted member failure")?;
        }
        block_required_dependents(
            project,
            pack_id,
            member_id,
            &FailureKind::Permanent,
            &detail,
        )?;
        refresh_pack_state(project, pack_id)?;
        return Ok(MemberDispatch::Failed { reason: detail });
    }
    Ok(MemberDispatch::Deferred {
        reason: format!("member not dispatchable from state {state}"),
    })
}

/// Confirm the claimed linkage names the created row, read-only. Any
/// mismatch fails the dispatch (never pretends success); recovery
/// reconciles from rows.
fn verify_member_linkage(
    project: &ProjectState,
    pack_id: &str,
    member_id: &str,
    job_id: &str,
) -> Result<(), PackError> {
    let pack =
        load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
    let member = pack
        .members
        .iter()
        .find(|m| m.member_id == member_id)
        .ok_or_else(|| PackError(format!("{member_id} is not part of pack {pack_id}")))?;
    if member.job_id.as_deref() != Some(job_id) {
        return Err(PackError(format!(
            "member {member_id} no longer links the claimed job {job_id}"
        )));
    }
    let exists: bool = project.with_db(|db| {
        db.query_row(
            "SELECT COUNT(*) FROM jobs WHERE job_id=?1",
            rusqlite::params![job_id],
            |row| row.get::<_, i64>(0),
        )
        .map(|count| count == 1)
    })?;
    if !exists {
        return Err(PackError(format!(
            "claimed job {job_id} has no row; recovery re-dispatches it"
        )));
    }
    Ok(())
}

/// Undo a claim whose creation was refused: return the member to its
/// pre-claim dispatchable state with the linkage cleared AND the claim's
/// attempt rewound. A refused creation never reached a provider, so it
/// must not consume budget. CollisionGate: a row already owning the
/// claimed id adopts only when fully verified (linkage intact, id
/// re-derives from persisted attempts, type compatible, payload matches);
/// an unverifiable row fails closed Permanent; a reset-after-materialized
/// row defers for convergence.
fn compensate_member_claim(
    project: &ProjectState,
    pack_id: &str,
    member_id: &str,
    job_id: &str,
    error: &PackError,
    input: &BuiltPackInput,
) -> Result<MemberDispatch, PackError> {
    let reason = error.0.clone();
    let row: Option<(String, String, String)> = project.with_db(|db| {
        db.query_row(
            "SELECT job_type, status, payload_json FROM jobs WHERE job_id=?1",
            rusqlite::params![job_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
    })?;
    if let Some((row_type, _row_status, row_payload)) = row {
        let member_row: Option<(Option<String>, i64)> = project.with_db(|db| {
            db.query_row(
                "SELECT job_id, attempts FROM pack_members WHERE member_id=?1 AND pack_id=?2",
                rusqlite::params![member_id, pack_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
        })?;
        let names_it = member_row
            .as_ref()
            .and_then(|(linked, _)| linked.as_deref())
            == Some(job_id);
        if !names_it {
            return Ok(MemberDispatch::Deferred {
                reason: format!(
                    "job {job_id} materialized while the claim was reset; re-dispatch converges"
                ),
            });
        }
        let identity_binds = member_row
            .map(|(_, attempts)| {
                pack_attempt_job_id(pack_id, member_id, attempts.max(0) as u32) == job_id
            })
            .unwrap_or(false);
        let pack_now =
            load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
        let capability = pack_now
            .members
            .iter()
            .find(|m| m.member_id == member_id)
            .map(|m| m.capability)
            .unwrap_or(TaskCapability::Planning);
        let verified = identity_binds
            && pack_job_type_compatible(capability, &row_type)
            && payload_matches_pack_input(input, &row_type, &row_payload);
        if verified {
            return reconcile_linked_member(project, pack_id, member_id, job_id);
        }
        let failed = project.with_db(|db| {
            db.execute(
                &format!("UPDATE pack_members SET member_state='failed', error_kind='permanent', error_detail=?1, updated_at_ms=?2 WHERE member_id=?3 AND pack_id=?4{FENCE}"),
                rusqlite::params![format!("job identity {job_id} is already owned by an unverifiable row (type {row_type}): {reason}"), now_ms(), member_id, pack_id, fence_epoch(project)],
            )
        })?;
        reject_stale_write(project, failed, "the unverifiable-linkage failure")?;
        refresh_pack_state(project, pack_id)?;
        return Ok(MemberDispatch::Failed { reason });
    }
    // No row: rewind the consumed attempt and return to the dispatchable
    // state the member held before the claim.
    let rewound = project.with_db(|db| {
        db.execute(
            &format!("UPDATE pack_members SET member_state='planned', job_id=NULL, attempts=CASE WHEN attempts > 0 THEN attempts - 1 ELSE 0 END, error_detail=?1, updated_at_ms=?2 WHERE member_id=?3 AND pack_id=?4 AND member_state='running' AND job_id=?5{FENCE}"),
            rusqlite::params![reason, now_ms(), member_id, pack_id, job_id, fence_epoch(project)],
        )
    })?;
    // A refused rewind must not be reported as a deferral this session can act on.
    reject_stale_write(project, rewound, "the claim compensation")?;
    refresh_pack_state(project, pack_id)?;
    Ok(MemberDispatch::Deferred { reason })
}

// ── Driver ───────────────────────────────────────────────────────────────

/// Advance one pack: synchronize linked jobs, triage linkages, authorize
/// retries, then dispatch eligible members. Explicitly invoked, bounded
/// by member count + 1, no locks held across provider calls.
///
/// Idempotent: a settled pack dispatches nothing. Refusals defer with
/// the reason recorded; only an exhausted budget fails a member.
/// Material/Video/Mesh-without-Blender and other unadmittable members
/// defer honestly every pass instead of failing spuriously.
pub fn advance_pack(
    project: &ProjectState,
    pack_id: &str,
    ctx: &PackDispatchContext<'_>,
) -> Result<PackAdvanceOutcome, PackError> {
    let mut outcome = PackAdvanceOutcome {
        pack_id: pack_id.to_string(),
        ..PackAdvanceOutcome::default()
    };
    // R9 recovery first: retire what a dead worker left `running` past its
    // lease, so the sync below observes settled rows. Safe while working —
    // live heartbeats renew leases, and this only retires expired ones.
    //
    // A failed recovery fails the whole pass, never a discarded `let _ =`:
    // recovery is also the only ownership proof this driver has (no pack
    // write asks who owns the project), so continuing would let a session
    // whose lock was taken over rewrite packs and dispatch from rows another
    // session owns. The original `JobError` (lock, database, io) travels in
    // the message so the caller reports why the pass did not run. Recovery
    // commits row by row, so a failure part way through leaves the rows it
    // already settled settled; the next pass selects only rows still
    // `running` and resumes.
    crate::jobs::recover_expired(project).map_err(|error| {
        PackError(format!(
            "job recovery failed before advancing pack {pack_id}: {error}"
        ))
    })?;
    require_owner(project, "advance_pack")?;
    // Pack-level approval gate: while the pack requires approval at a
    // revision that was never approved, nothing dispatches — members
    // cannot bypass the plan gate through the driver.
    {
        let pack =
            load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
        if project.manifest.project_id != pack.project_id {
            return Err(PackError(format!(
                "pack {pack_id} does not belong to this project"
            )));
        }
        if pack.pack_approval_required && pack.approved_revision != Some(pack.revision) {
            let changed = project.with_db(|db| {
                db.execute(
                    &format!("UPDATE pack_plans SET state='awaiting_approval', updated_at_ms=?1 WHERE pack_id=?2 AND state NOT IN ('cancelled','completed','failed','partially_complete','awaiting_approval'){FENCE}"),
                    rusqlite::params![now_ms(), pack_id, fence_epoch(project)],
                )
            })?;
            reject_stale_write(project, changed, "the approval gate")?;
            outcome.pack_state = PackState::AwaitingApproval.as_str().to_string();
            return Ok(outcome);
        }
    }
    let member_count = load_pack(project, pack_id)?
        .map(|pack| pack.members.len())
        .unwrap_or(0);
    let mut skipped: Vec<String> = Vec::new();
    for _ in 0..=member_count {
        let synced = synchronize_members(project, pack_id)?;
        outcome.synced += synced;
        triage_linked_members(project, pack_id)?;
        let retried = authorize_pack_retries(project, pack_id)?;
        outcome.retried.extend(retried);
        let pack =
            load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
        if project.manifest.project_id != pack.project_id {
            return Err(PackError(format!(
                "pack {pack_id} does not belong to this project"
            )));
        }
        outcome.pack_state = pack.state.as_str().to_string();
        if pack.state == PackState::Cancelled || pack.state == PackState::Completed {
            return Ok(outcome);
        }
        let next = pack
            .members
            .iter()
            .filter(|m| {
                matches!(m.member_state, MemberState::Planned | MemberState::Ready)
                    && !skipped.iter().any(|id| id == &m.member_id)
            })
            .filter(|m| {
                // Member-level approval gate.
                if m.approval_required && m.approved_revision != Some(pack.revision) {
                    return false;
                }
                // Required dependencies must be completed; optional
                // dependencies may have failed/been cancelled and never
                // block (their absence only means no input flows).
                m.depends_on.iter().all(|dep| {
                    pack.members
                        .iter()
                        .any(|o| &o.member_id == dep && o.member_state == MemberState::Completed)
                })
            })
            .find(|m| m.capability.job_type().is_some())
            .map(|m| m.member_id.clone());
        let Some(next) = next else {
            // No dispatchable member with a job path: record honest
            // deferrals for members that are eligible but capability-routed
            // elsewhere, so the outcome explains the idle pass.
            let pack2 = load_pack(project, pack_id)?
                .ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
            for member in &pack2.members {
                if !matches!(
                    member.member_state,
                    MemberState::Planned | MemberState::Ready
                ) {
                    continue;
                }
                if member.capability.job_type().is_some() {
                    continue;
                }
                let deps_ok = member.depends_on.iter().all(|dep| {
                    pack2
                        .members
                        .iter()
                        .any(|o| &o.member_id == dep && o.member_state == MemberState::Completed)
                });
                if deps_ok
                    && !(member.approval_required
                        && member.approved_revision != Some(pack2.revision))
                {
                    outcome.deferred.push((
                        member.member_id.clone(),
                        format!(
                            "capability {} has no pack dispatch path",
                            member.capability.as_str()
                        ),
                    ));
                }
            }
            return Ok(outcome);
        };
        match dispatch_member(project, pack_id, &next, ctx)? {
            MemberDispatch::Dispatched { job_id } => {
                outcome.dispatched.push(job_id);
            }
            MemberDispatch::Deferred { reason } => {
                outcome.deferred.push((next.clone(), reason));
                skipped.push(next);
            }
            MemberDispatch::Failed { reason } => {
                // A dispatch-time terminal failure blocks required dependents
                // immediately — the same propagation synchronize applies to
                // observed failures. Without this, dependents of a member
                // failed closed at the claim/creation gate (whose linked job
                // may never reach a terminal row) would wait unlabeled.
                let failed_kind = load_pack(project, pack_id)
                    .ok()
                    .flatten()
                    .and_then(|p| {
                        p.members
                            .iter()
                            .find(|m| m.member_id == next)
                            .and_then(|m| m.error_kind)
                    })
                    .unwrap_or(FailureKind::Permanent);
                block_required_dependents(project, pack_id, &next, &failed_kind, &reason)?;
                refresh_pack_state(project, pack_id)?;
                outcome.failed.push((next, reason));
                return Ok(outcome);
            }
        }
    }
    let pack =
        load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
    outcome.pack_state = pack.state.as_str().to_string();
    Ok(outcome)
}

// ── Retry ────────────────────────────────────────────────────────────────
//
// Authorization and claiming are separate: authorizing moves a member
// `Failed` → `Ready` without touching `attempts`; the attempt number is
// minted exactly once, later, by the atomic dispatch claim (TX1), so a
// crash or refusal between authorization and creation can never burn
// budget on work that never started. Retried members re-verify the old
// job (terminal, worker-marked retryable) before superseding it.
//
// Preservation policy: a retry revives exactly the failed member.
// Completed members — including completed downstream members of a
// retried upstream — are never regenerated or reset by the retry path:
// the retry reuses the same approved effective inputs, so downstream
// outputs built from those inputs stand. Invalidating a completed
// downstream is an explicit operator decision through
// `invalidate_downstream(..., include_completed=true)`, never a silent
// side effect (a completed upstream cannot be retried at all).

/// Authorize retries for failed pack members whose failure is retryable,
/// whose budget remains, and whose previous attempt ended in a terminal,
/// non-completed job the worker itself marked retryable. One conditional
/// UPDATE wins per member; concurrent callers race safely. Never
/// increments `attempts`. Returns the authorized member ids.
pub fn authorize_pack_retries(
    project: &ProjectState,
    pack_id: &str,
) -> Result<Vec<String>, PackError> {
    require_owner(project, "authorize_pack_retries")?;
    let pack =
        load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
    if project.manifest.project_id != pack.project_id {
        return Err(PackError(format!(
            "pack {pack_id} does not belong to this project"
        )));
    }
    if pack.state == PackState::Cancelled {
        return Ok(Vec::new());
    }
    let mut authorized = Vec::new();
    for member in &pack.members {
        if member.member_state != MemberState::Failed {
            continue;
        }
        if !member
            .error_kind
            .map(FailureKind::is_retryable)
            .unwrap_or(false)
        {
            continue;
        }
        if member.attempts >= member.max_attempts {
            continue;
        }
        let Some(old_id) = member.job_id.as_deref() else {
            continue;
        };
        let row: Option<(String, bool)> = project.with_db(|db| {
            db.query_row(
                "SELECT status, retryable FROM jobs WHERE job_id=?1",
                rusqlite::params![old_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
        })?;
        let Some((old_status, worker_retryable)) = row else {
            continue;
        };
        if old_status == "completed" || !worker_retryable {
            continue;
        }
        if !matches!(old_status.as_str(), "failed" | "cancelled") {
            continue;
        }
        let changed: usize = project.with_db(|db| {
            db.execute(
                &format!("UPDATE pack_members SET member_state='ready', updated_at_ms=?1 WHERE member_id=?2 AND pack_id=?3 AND member_state='failed' AND attempts<?4 AND error_kind IN ('provider_unavailable','timeout','recoverable'){FENCE}"),
                rusqlite::params![now_ms(), member.member_id, pack_id, member.max_attempts, fence_epoch(project)],
            )
        })?;
        reject_stale_write(project, changed, "the retry authorization")?;
        if changed == 1 {
            authorized.push(member.member_id.clone());
        }
    }
    if !authorized.is_empty() {
        refresh_pack_state(project, pack_id)?;
    }
    Ok(authorized)
}

/// Retry exactly one failed member. Refuses completed members (no
/// regeneration without an explicit operation), non-retryable kinds,
/// spent budgets, live previous attempts, and worker-refused (`retryable
/// = 0) rows. On success the member is `Ready` for the next driver pass;
/// successful siblings are untouched.
pub fn retry_member(
    project: &ProjectState,
    pack_id: &str,
    member_id: &str,
) -> Result<(), PackError> {
    require_owner(project, "retry_member")?;
    let pack =
        load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
    if project.manifest.project_id != pack.project_id {
        return Err(PackError(format!(
            "pack {pack_id} does not belong to this project"
        )));
    }
    if pack.state == PackState::Cancelled {
        return Err(PackError("pack is cancelled; retry is refused".into()));
    }
    let member = pack
        .members
        .iter()
        .find(|m| m.member_id == member_id)
        .ok_or_else(|| PackError(format!("{member_id} is not part of pack {pack_id}")))?;
    if member.member_state == MemberState::Completed {
        return Err(PackError(format!(
            "{member_id} is completed; retry would regenerate a successful asset"
        )));
    }
    if member.member_state != MemberState::Failed {
        return Err(PackError(format!(
            "{member_id} is {}, not failed",
            member.member_state.as_str()
        )));
    }
    if !member
        .error_kind
        .map(FailureKind::is_retryable)
        .unwrap_or(false)
    {
        return Err(PackError(format!(
            "{member_id} failed for a reason a retry cannot fix ({})",
            member
                .error_kind
                .map(FailureKind::as_str)
                .unwrap_or("unclassified")
        )));
    }
    if member.attempts >= member.max_attempts {
        return Err(PackError(format!(
            "{member_id} has used {}/{} attempts",
            member.attempts, member.max_attempts
        )));
    }
    let old_id = member
        .job_id
        .clone()
        .ok_or_else(|| PackError(format!("{member_id} has no previous attempt to supersede")))?;
    let row: Option<(String, bool)> = project.with_db(|db| {
        db.query_row(
            "SELECT status, retryable FROM jobs WHERE job_id=?1",
            rusqlite::params![old_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
    })?;
    let (old_status, worker_retryable) = row.ok_or_else(|| {
        PackError(format!(
            "{member_id} links missing job {old_id}; reconcile first"
        ))
    })?;
    if old_status == "completed" {
        return Err(PackError(format!(
            "{member_id} links a completed job; reconcile first"
        )));
    }
    if !worker_retryable {
        return Err(PackError(format!(
            "{member_id} previous attempt is not worker-retryable"
        )));
    }
    if !matches!(old_status.as_str(), "failed" | "cancelled") {
        return Err(PackError(format!(
            "{member_id} previous attempt is still {old_status}"
        )));
    }
    let changed = project.with_db(|db| {
        db.execute(
            &format!("UPDATE pack_members SET member_state='ready', updated_at_ms=?1 WHERE member_id=?2 AND pack_id=?3 AND member_state='failed' AND attempts<?4 AND error_kind IN ('provider_unavailable','timeout','recoverable'){FENCE}"),
            rusqlite::params![now_ms(), member_id, pack_id, member.max_attempts, fence_epoch(project)],
        )
    })?;
    if changed != 1 {
        reject_stale_write(project, changed, "the retry authorization")?;
        return Err(PackError(format!(
            "{member_id} could not be authorized (lost a race or left the failed state)"
        )));
    }
    refresh_pack_state(project, pack_id)?;
    Ok(())
}

// ── Cancellation ─────────────────────────────────────────────────────────

/// Cancel a pack: stop dispatching, mark every non-terminal member
/// cancelled, preserve completed members and assets. Returns the linked
/// live jobs so the caller can issue cancellation requests through the
/// canonical job paths. Idempotent.
pub fn cancel_pack(
    project: &ProjectState,
    pack_id: &str,
) -> Result<(PackPlan, Vec<String>), PackError> {
    require_owner(project, "cancel_pack")?;
    let pack =
        load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
    if project.manifest.project_id != pack.project_id {
        return Err(PackError(format!(
            "pack {pack_id} does not belong to this project"
        )));
    }
    if pack.state.is_terminal() {
        return Ok((pack, Vec::new()));
    }
    let now = now_ms();
    let (live_opt, stale): (Option<Vec<String>>, bool) = project.with_db(|db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut live = Vec::new();
        {
            let mut statement = tx.prepare(
                "SELECT m.job_id FROM pack_members m JOIN jobs j ON j.job_id = m.job_id WHERE m.pack_id=?1 AND m.member_state IN ('running') AND j.status IN ('queued','running')",
            )?;
            let mut rows = statement.query(rusqlite::params![pack_id])?;
            while let Some(row) = rows.next()? {
                live.push(row.get::<_, String>(0)?);
            }
        }
        // Guard the terminal write FIRST: a concurrent completion may have
        // settled the pack between the in-memory check and this
        // transaction. A settled pack is never overwritten by a late
        // cancellation — and when the guard refuses, the transaction rolls
        // back, so no member is half-cancelled under a settled pack either.
        let settled = tx.execute(
            &format!("UPDATE pack_plans SET state='cancelled', updated_at_ms=?1 WHERE pack_id=?2 AND state NOT IN ('completed','failed','cancelled'){FENCE}"),
            rusqlite::params![now, pack_id, fence_epoch(project)],
        )?;
        if settled != 1 {
            // Classify through this transaction: the fence row cannot move while
            // this write transaction holds the database write lock, so a moved
            // epoch is a real takeover, not a timing artifact.
            let live: bool = tx.query_row(
                "SELECT COALESCE((SELECT epoch FROM project_fence WHERE id = 1), -1) = ?1",
                rusqlite::params![fence_epoch(project)],
                |row| row.get(0),
            )?;
            return Ok((None, !live));
        }
        tx.execute(
            &format!("UPDATE pack_members SET member_state='cancelled', error_detail='cancelled with the pack', updated_at_ms=?1 WHERE pack_id=?2 AND member_state NOT IN ('completed','failed','cancelled'){FENCE}"),
            rusqlite::params![now, pack_id, fence_epoch(project)],
        )?;
        tx.commit()?;
        Ok((Some(live), false))
    })?;
    if stale {
        return Err(stale_owner_error("the pack cancellation"));
    }
    let Some(live_jobs) = live_opt else {
        // Lost the race with terminal settlement: report the truth as it
        // stands instead of claiming a cancellation that did not happen.
        let pack =
            load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
        return Ok((pack, Vec::new()));
    };
    let pack =
        load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
    Ok((pack, live_jobs))
}

/// Cancel exactly one member and its live job. Required dependents become
/// `Blocked` (never silently cancelled); unrelated successful members
/// are untouched. Idempotent.
pub fn cancel_member(
    project: &ProjectState,
    pack_id: &str,
    member_id: &str,
) -> Result<(PackPlan, Vec<String>), PackError> {
    require_owner(project, "cancel_member")?;
    let pack =
        load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
    if project.manifest.project_id != pack.project_id {
        return Err(PackError(format!(
            "pack {pack_id} does not belong to this project"
        )));
    }
    let member = pack
        .members
        .iter()
        .find(|m| m.member_id == member_id)
        .ok_or_else(|| PackError(format!("{member_id} is not part of pack {pack_id}")))?;
    if member.member_state == MemberState::Completed {
        return Err(PackError(format!(
            "{member_id} is completed and is preserved"
        )));
    }
    if member.member_state == MemberState::Cancelled {
        return Ok((pack, Vec::new()));
    }
    let (live_jobs, cancelled): (Vec<String>, usize) = project.with_db(|db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut live = Vec::new();
        if let Some(job_id) = member.job_id.as_deref() {
            let status: Option<String> = tx
                .query_row("SELECT status FROM jobs WHERE job_id=?1", rusqlite::params![job_id], |row| row.get(0))
                .optional()?;
            if matches!(status.as_deref(), Some("queued") | Some("running")) {
                live.push(job_id.to_string());
            }
        }
        let cancelled = tx.execute(
            &format!("UPDATE pack_members SET member_state='cancelled', error_detail='cancelled individually', updated_at_ms=?1 WHERE member_id=?2 AND pack_id=?3 AND member_state NOT IN ('completed','cancelled'){FENCE}"),
            rusqlite::params![now_ms(), member_id, pack_id, fence_epoch(project)],
        )?;
        tx.commit()?;
        Ok((live, cancelled))
    })?;
    reject_stale_write(project, cancelled, "the member cancellation")?;
    block_required_dependents(
        project,
        pack_id,
        member_id,
        &FailureKind::Permanent,
        "cancelled individually",
    )?;
    let pack = refresh_pack_state(project, pack_id)?;
    Ok((pack, live_jobs))
}

// ── Recovery ─────────────────────────────────────────────────────────────

/// Reconcile persisted pack/member/task/job state after restart without
/// dispatching: reload, sync linked jobs, triage linkages, re-derive
/// pack state. Never creates jobs; resume with [`advance_pack`].
pub fn recover_pack(project: &ProjectState, pack_id: &str) -> Result<PackPlan, PackError> {
    require_owner(project, "recover_pack")?;
    synchronize_members(project, pack_id)?;
    triage_linked_members(project, pack_id)?;
    refresh_pack_state(project, pack_id)
}

// ── Final validation ─────────────────────────────────────────────────────

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PackValidationReport {
    pub pack_id: String,
    pub revision: i64,
    pub verdict: String,
    pub checks: Vec<(String, bool, String)>,
}

impl PackValidationReport {
    pub fn passed(&self) -> bool {
        self.verdict == "valid" || self.verdict == "valid_partial"
    }
}

/// Deterministic final validation over persisted rows. `valid` means
/// releasable as a complete pack; `valid_partial` means releasable as a
/// documented partial (required work complete, optional fallout only);
/// anything else blocks release.
///
/// The verdict derives from canonical evidence — never from the pack
/// state's label: a pack marked `Completed` with a missing required
/// output still fails here.
pub fn validate_pack(
    project: &ProjectState,
    pack_id: &str,
) -> Result<PackValidationReport, PackError> {
    let pack =
        load_pack(project, pack_id)?.ok_or_else(|| PackError(format!("no pack {pack_id}")))?;
    if project.manifest.project_id != pack.project_id {
        return Err(PackError(format!(
            "pack {pack_id} does not belong to this project"
        )));
    }
    let mut checks: Vec<(String, bool, String)> = Vec::new();
    let mut check = |id: &str, ok: bool, detail: &str| {
        checks.push((id.to_string(), ok, detail.to_string()));
    };
    // 1–3: identity, ownership, revision.
    check(
        "pack_identity",
        !pack.pack_id.trim().is_empty(),
        "pack id present",
    );
    check(
        "pack_ownership",
        pack.project_id == project.manifest.project_id,
        "pack belongs to this project",
    );
    check("pack_revision", pack.revision >= 1, "revision recorded");
    // 4: no duplicate member ids (persisted evidence, not the spec).
    {
        let mut ids: BTreeSet<&str> = BTreeSet::new();
        let mut dup = false;
        for m in &pack.members {
            if !ids.insert(m.member_id.as_str()) {
                dup = true;
            }
        }
        check(
            "member_ids_unique",
            !dup,
            if dup {
                "duplicate member id persisted"
            } else {
                "member ids unique"
            },
        );
    }
    // 5: every member references this pack (loaded by pack_id — structural).
    check(
        "member_pack_linkage",
        pack.members.iter().all(|m| m.pack_id == pack.pack_id),
        "members belong to this pack",
    );
    // 6: dependency graph still acyclic and internal.
    let dag_ok = (|| -> Result<(), PackError> {
        for m in &pack.members {
            for dep in m.depends_on.iter().chain(m.optional_depends_on.iter()) {
                if !pack.members.iter().any(|o| &o.member_id == dep) {
                    return Err(PackError(format!("unknown dependency {dep}")));
                }
            }
        }
        assert_no_required_cycle(&pack.members)
    })();
    check(
        "dependency_graph",
        dag_ok.is_ok(),
        &dag_ok
            .map(|_| "dependencies internal and acyclic".to_string())
            .unwrap_or_else(|e| e.0),
    );
    // 7: required members all completed.
    let required_incomplete: Vec<&str> = pack
        .members
        .iter()
        .filter(|m| m.required && m.member_state != MemberState::Completed)
        .map(|m| m.member_id.as_str())
        .collect();
    check(
        "required_members_complete",
        required_incomplete.is_empty(),
        &if required_incomplete.is_empty() {
            "all required members completed".to_string()
        } else {
            format!(
                "incomplete required members: {}",
                required_incomplete.join(",")
            )
        },
    );
    // 8: no failed/blocked required member counted as complete.
    let required_bad = pack.members.iter().any(|m| {
        m.required
            && matches!(
                m.member_state,
                MemberState::Failed | MemberState::Blocked | MemberState::Cancelled
            )
    });
    check(
        "no_failed_required",
        !required_bad,
        if required_bad {
            "a required member failed/was blocked/cancelled"
        } else {
            "no failed required member"
        },
    );
    // 9: optional failure policy — documents, never blocks release.
    let optional_failed: Vec<&str> = pack
        .members
        .iter()
        .filter(|m| !m.required && m.member_state == MemberState::Failed)
        .map(|m| m.member_id.as_str())
        .collect();
    check(
        "optional_failures_documented",
        true,
        &if optional_failed.is_empty() {
            "no optional failures".to_string()
        } else {
            format!(
                "optional failures (release as partial): {}",
                optional_failed.join(",")
            )
        },
    );
    // 10: required member/task/job linkage present.
    let linkage_ok = pack
        .members
        .iter()
        .filter(|m| m.required)
        .all(|m| m.job_id.is_some());
    check(
        "member_job_linkage",
        linkage_ok,
        if linkage_ok {
            "required members link jobs"
        } else {
            "a required member has no linked job"
        },
    );
    // 11: required outputs exist (member output linkage).
    let outputs_ok = pack
        .members
        .iter()
        .filter(|m| m.required)
        .all(|m| m.output_asset_id.is_some());
    check(
        "required_outputs_present",
        outputs_ok,
        if outputs_ok {
            "required outputs linked"
        } else {
            "a required member has no output asset"
        },
    );
    // 12–14: output ownership, existence, provenance re-verified.
    let mut ownership_ok = true;
    let mut ownership_detail = "outputs owned by this project with valid provenance".to_string();
    for m in pack
        .members
        .iter()
        .filter(|m| m.member_state == MemberState::Completed)
    {
        let Some(asset_id) = m.output_asset_id.as_deref() else {
            ownership_ok = false;
            ownership_detail = format!("completed member {} has no output asset", m.member_id);
            break;
        };
        match member_output_asset(project, pack_id, &m.member_id)? {
            Some(verified) if verified == asset_id => {}
            _ => {
                ownership_ok = false;
                ownership_detail = format!(
                    "completed member {} output failed provenance re-verification",
                    m.member_id
                );
                break;
            }
        }
    }
    check("output_ownership", ownership_ok, &ownership_detail);
    // 15: no cancelled member counted as success.
    let cancelled_success = pack
        .members
        .iter()
        .any(|m| m.member_state == MemberState::Cancelled && m.output_asset_id.is_some());
    check(
        "no_cancelled_success",
        !cancelled_success,
        if cancelled_success {
            "a cancelled member carries an output"
        } else {
            "no cancelled member counted as success"
        },
    );
    // 16: no duplicate outputs assigned to two members.
    {
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut dup = false;
        for m in &pack.members {
            if let Some(asset) = m.output_asset_id.as_deref()
                && !seen.insert(asset)
            {
                dup = true;
            }
        }
        check(
            "outputs_unique",
            !dup,
            if dup {
                "one output assigned to two members"
            } else {
                "outputs unique per member"
            },
        );
    }
    // 17: pack approval current (when required).
    let approval_ok = !pack.pack_approval_required || pack.approved_revision == Some(pack.revision);
    check(
        "pack_approval_current",
        approval_ok,
        if approval_ok {
            "pack approval current or not required"
        } else {
            "pack approval missing for this revision"
        },
    );
    // 18: member approvals current (when required).
    let member_approval_ok = pack
        .members
        .iter()
        .all(|m| !m.approval_required || m.approved_revision == Some(pack.revision));
    check(
        "member_approvals_current",
        member_approval_ok,
        if member_approval_ok {
            "member approvals current or not required"
        } else {
            "a member approval is stale for this revision"
        },
    );
    // 19: no member awaiting approval counted complete — structural
    // (approval moves members out of AwaitingApproval; Completed never
    // carries that state).
    let approval_complete_ok = !pack.members.iter().any(|m| {
        m.member_state == MemberState::Completed
            && m.approval_required
            && m.approved_revision != Some(pack.revision)
    });
    check(
        "approvals_before_completion",
        approval_complete_ok,
        if approval_complete_ok {
            "completions carry current approvals"
        } else {
            "a completion lacks its required approval"
        },
    );
    // 20: pack state truthful (Completed only if required work complete).
    let state_ok = pack.state != PackState::Completed || required_incomplete.is_empty();
    check(
        "pack_state_truthful",
        state_ok,
        if state_ok {
            "pack state agrees with member evidence"
        } else {
            "pack marked completed with incomplete required work"
        },
    );
    // Verdict. `invalid` means contradictory evidence (failed required
    // work, foreign/dangling outputs, duplicates, broken linkage, stale
    // approvals counted as complete). Mere incompleteness — required work
    // not yet done, jobs not yet linked, outputs not yet present — is
    // `non_releasable`, never `invalid`. Approval gaps report as
    // `awaiting_approval` unless corruption is present.
    let hard_fail = checks.iter().any(|(id, ok, _)| {
        !ok && !matches!(
            id.as_str(),
            "required_members_complete"
                | "member_job_linkage"
                | "required_outputs_present"
                | "optional_failures_documented"
                | "pack_approval_current"
                | "member_approvals_current"
        )
    });
    let awaiting = pack.state == PackState::AwaitingApproval
        || pack
            .members
            .iter()
            .any(|m| m.member_state == MemberState::AwaitingApproval)
        || !approval_ok
        || !member_approval_ok;
    let verdict = if hard_fail {
        "invalid"
    } else if awaiting {
        "awaiting_approval"
    } else if required_incomplete.is_empty() && outputs_ok {
        if optional_failed.is_empty()
            && pack
                .members
                .iter()
                .all(|m| m.member_state == MemberState::Completed)
        {
            "valid"
        } else {
            "valid_partial"
        }
    } else {
        "non_releasable"
    };
    Ok(PackValidationReport {
        pack_id: pack_id.to_string(),
        revision: pack.revision,
        verdict: verdict.to_string(),
        checks,
    })
}

// ── Tests: cross-process ownership ────────────────────────────────────────
//
// These run real, separate OS processes. Each child re-executes this test
// binary with `--exact <this module's helper>` and talks a tiny line protocol on
// stdin/stdout, so the child opens the project through the production
// `ProjectState::open` path and nothing in the harness stands in for the lock,
// the classifier or the epoch publication.
//
// Windows-only: the claim path is platform-specific — `open_released_lock_exclusively`
// and its `FILE_SHARE_*` handling are `#[cfg(windows)]` (`project.rs:655-670`), Unix
// takes `clear_released_lock` instead (`:906-907`), and the harness strands a live
// record by rewriting it in place, which relies on those sharing modes. None of that
// has been validated on Unix, so the module is compiled only where it has been run.
#[cfg(all(test, windows))]
mod ownership_process_tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::path::{Path, PathBuf};
    use std::process::{Child, ChildStdin, Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
    use std::time::{Duration, Instant};

    const MARKER: &str = "#CHILD#";
    /// Only a deadlock guard: no assertion depends on how long a child takes.
    const CHILD_TIMEOUT: Duration = Duration::from_secs(120);
    /// Completion polling interval. Chosen to avoid busy-spinning; it is never an
    /// input to an assertion.
    const CHILD_POLL: Duration = Duration::from_millis(25);
    /// Names each child's stderr file; two children can share a mode.
    static CHILD_LOG_SEQ: AtomicU64 = AtomicU64::new(0);
    /// A pid no process can have, so the real classifier calls the record `Stale`.
    const STRANDED_PID: u32 = 4_000_000_000;

    /// The production refusal wordings this harness asserts against, quoted by
    /// value because the harness depends on no production API beyond the message
    /// text:
    /// - `LockObservation::live_refusal` (`project.rs:314-328`) renders
    ///   [`LIVE_OWNER_PHRASE`] and is its only producer in the tree;
    /// - `LockClaim::claim` and `open_released_lock_exclusively` (`project.rs:668`,
    ///   `:901`, `:964`, `:980`) render [`SAME_TIME_PHRASES`] when two opens collide
    ///   inside the claim itself;
    /// - `LockObservation::refusal` and the `Unavailable` arm (`project.rs:281-312`,
    ///   `:944-950`) render the invalid-state markers.
    ///
    /// The coupling to prose is an accepted limitation: it cannot be removed
    /// without a production API that classifies refusals, and adding one for the
    /// tests' sake is out of scope. Centralising it here confines the duplication
    /// to one place, pinned by `loser_refusal_classifier_accepts_only_ownership_exclusions`.
    const LIVE_OWNER_PHRASE: &str = "A live owner cannot be taken over";
    const SAME_TIME_PHRASES: [&str; 2] = [
        "another session acquired the project lock at the same time",
        "another session claimed the project lock at the same time",
    ];
    const INVALID_STATE_MARKERS: [&str; 10] = [
        "cannot be verified",
        "on another host",
        "cannot be parsed",
        "cannot be read",
        "not a project directory",
        "refusing to open or overwrite",
        "corrupt",
        "unverifiable",
        "unavailable",
        "malformed",
    ];

    fn pack_spec(pack_id: &str) -> PackSpec {
        PackSpec {
            pack_id: pack_id.into(),
            goal: format!("process pack {pack_id}"),
            style: StyleSpec::default(),
            reference_ids: vec![],
            pack_approval_required: false,
            members: vec![MemberSpec {
                member_id: format!("{pack_id}-img"),
                capability: "image".into(),
                prompt: "a process-test asset".into(),
                required: true,
                depends_on: vec![],
                optional_depends_on: vec![],
                style_override: BTreeMap::new(),
                approval_required: false,
                max_attempts: None,
            }],
        }
    }

    /// The child side. Runs only when the parent asks for it; otherwise it is an
    /// ordinary no-op test so a normal `cargo test` stays green.
    // engine: free reason=child side of the cross-process pack test, re-invoked by its parent with NEXORA_PROCESS_MODE and ROOT set conditional=NEXORA_PROCESS_MODE
    #[test]
    fn child_helper() {
        let Ok(mode) = std::env::var("NEXORA_PROCESS_MODE") else {
            return;
        };
        let root = PathBuf::from(std::env::var("NEXORA_PROCESS_ROOT").expect("a project root"));
        let stdin = std::io::stdin();
        let mut lines = stdin.lock().lines();

        let say = |line: String| {
            println!("{MARKER}{line}");
            let _ = std::io::stdout().flush();
        };

        // `race` children wait for the shared start line so both attempt the open
        // in the same generation instead of one finishing first.
        if mode == "race" {
            let _ = lines.next();
        }

        let project = match ProjectState::open(&root) {
            Ok(project) => project,
            Err(error) => {
                say(format!("refused:{error}"));
                return;
            }
        };
        say(format!("opened:{}", project.fence_epoch()));

        // `idle` answers once and then stays alive on purpose, so the parent's
        // deadline has to be what ends it.
        if mode == "idle" {
            loop {
                std::thread::sleep(Duration::from_secs(30));
            }
        }

        for line in lines.map(|line| line.unwrap_or_default()) {
            let command = line.trim();
            match command {
                "" => {}
                "release" => return,
                "fence" => {
                    let epoch: i64 = project
                        .with_db(|db| {
                            db.query_row(
                                "SELECT epoch FROM project_fence WHERE id = 1",
                                [],
                                |row| row.get(0),
                            )
                        })
                        .unwrap();
                    say(format!("fence:{epoch}"));
                }
                _ if command.starts_with("mutate:") => {
                    let pack_id = command.trim_start_matches("mutate:").to_string();
                    match plan_pack(&project, &pack_spec(&format!("{pack_id}-child"))) {
                        Ok(pack) => say(format!("mutate:ok:{}", pack.pack_id)),
                        Err(error) => say(format!("mutate:err:{}", error.0)),
                    }
                }
                _ if command.starts_with("claim:") => {
                    let rest = command.trim_start_matches("claim:");
                    let mut parts = rest.split(':');
                    let pack_id = parts.next().unwrap_or_default();
                    let member_id = parts.next().unwrap_or_default();
                    let revision: i64 = parts.next().unwrap_or("0").parse().unwrap_or(0);
                    match claim_member_for_dispatch(&project, pack_id, member_id, None, revision) {
                        Ok(_) => say("claim:ok".to_string()),
                        Err(error) => say(format!("claim:err:{}", error.0)),
                    }
                }
                _ if command.starts_with("job:") => {
                    let raw = command.trim_start_matches("job:");
                    let job = uuid::Uuid::parse_str(raw).expect("a job id");
                    match crate::jobs::insert_job_with_id_at_epoch(
                        &project,
                        &job,
                        "diagnostic.delay",
                        "{}".into(),
                        1,
                        project.fence_epoch(),
                    ) {
                        Ok(_) => say(format!("job:ok:{raw}")),
                        Err(error) => say(format!("job:err:{error}")),
                    }
                }
                other => say(format!("unknown:{other}")),
            }
        }
    }

    struct ChildProcess {
        child: Child,
        stdin: ChildStdin,
        lines: Receiver<String>,
        stderr_path: PathBuf,
        mode: String,
    }

    impl Drop for ChildProcess {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    impl ChildProcess {
        fn spawn(root: &Path, mode: &str) -> Self {
            // Diagnostics go to a file beside the project, never to a pipe the
            // parent would have to drain: a full pipe buffer would stop the child
            // mid-protocol and turn a panic into a hang.
            let stderr_path = root.with_file_name(format!(
                "child-{mode}-{}.stderr.log",
                CHILD_LOG_SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            let stderr = std::fs::File::create(&stderr_path).expect("a child stderr file");
            let mut child = Command::new(std::env::current_exe().expect("the test binary"))
                .args([
                    "--exact",
                    "asset_pack::ownership_process_tests::child_helper",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env("NEXORA_PROCESS_MODE", mode)
                .env("NEXORA_PROCESS_ROOT", root)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::from(stderr))
                .spawn()
                .expect("the helper test binary starts");
            let mode = mode.to_string();
            let stdin = child.stdin.take().expect("a stdin pipe");
            let stdout = child.stdout.take().expect("a stdout pipe");
            let (sender, lines) = mpsc::channel();
            std::thread::spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    // libtest prints its own banner on the same line as the first
                    // captured write, so the marker is searched, not anchored.
                    if let Some(index) = line.find(MARKER) {
                        let payload = &line[index + MARKER.len()..];
                        if sender.send(payload.trim_end().to_string()).is_err() {
                            break;
                        }
                    }
                }
            });
            Self {
                child,
                stdin,
                lines,
                stderr_path,
                mode,
            }
        }

        /// Writes one command line, reporting a dead child instead of panicking on
        /// the pipe so the caller can add its own diagnostics.
        fn try_send(&mut self, command: &str) -> std::io::Result<()> {
            writeln!(self.stdin, "{command}")?;
            self.stdin.flush()
        }

        fn send(&mut self, command: &str) {
            self.try_send(command)
                .unwrap_or_else(|error| panic!("{} cannot take a command: {error}", self.identity()));
        }

        fn next_line(&self) -> String {
            match self.lines.recv_timeout(CHILD_TIMEOUT) {
                Ok(line) => line,
                // The deadline is a deadlock guard, never evidence: it fires only
                // when the protocol itself is stuck.
                Err(RecvTimeoutError::Timeout) => panic!(
                    "the child blocked past the {CHILD_TIMEOUT:?} deadlock guard; child stderr:\n{}",
                    self.stderr_tail()
                ),
                Err(RecvTimeoutError::Disconnected) => panic!(
                    "the child exited without answering; child stderr:\n{}",
                    self.stderr_tail()
                ),
            }
        }

        fn expect_opened(&self) -> i64 {
            let line = self.next_line();
            line.strip_prefix("opened:")
                .unwrap_or_else(|| {
                    panic!(
                        "expected an opened epoch, got {line}; child stderr:\n{}",
                        self.stderr_tail()
                    )
                })
                .parse()
                .expect("an epoch number")
        }

        /// The last lines the child wrote to stderr, for failure messages only.
        fn stderr_tail(&self) -> String {
            let text = std::fs::read_to_string(&self.stderr_path).unwrap_or_default();
            let text = text.trim();
            if text.is_empty() {
                return "<the child wrote nothing to stderr>".to_string();
            }
            let all: Vec<&str> = text.lines().collect();
            all[all.len().saturating_sub(40)..].join("\n")
        }

        /// A child's identity, for diagnostics.
        fn identity(&self) -> String {
            format!("the {} child (pid {})", self.mode, self.child.id())
        }

        /// Waits for the child under a deadline, killing and reaping it on expiry.
        /// The poll interval only avoids busy-spinning: nothing here measures how
        /// fast a child runs, and a child that answers then wedges is exactly the
        /// hang the deadline exists to end.
        ///
        /// Returns the diagnostic instead of panicking, so a caller that already has
        /// context to add (a failed `release` write, say) can compose one message
        /// rather than nesting or replacing panics.
        fn try_wait_within(
            &mut self,
            deadline: Duration,
        ) -> Result<std::process::ExitStatus, String> {
            let until = Instant::now() + deadline;
            let identity = self.identity();
            loop {
                match self.child.try_wait() {
                    Ok(Some(status)) => return Ok(status),
                    Ok(None) => {}
                    Err(error) => {
                        return Err(format!("{identity}'s status cannot be read: {error}"))
                    }
                }
                if Instant::now() >= until {
                    // `kill` then `wait` is definitive, and stays safe when the child
                    // exited between the last `try_wait` and the kill.
                    let _ = self.child.kill();
                    let status = self.child.wait().expect("the killed child is reaped");
                    return Err(format!(
                        "{identity} did not finish within {deadline:?}; it was killed and reaped \
                         ({status}); child stderr:\n{}",
                        self.stderr_tail()
                    ));
                }
                std::thread::sleep(CHILD_POLL);
            }
        }

        /// `try_wait_within` when the caller has nothing to add: one panic, no nesting.
        fn wait_within(&mut self, deadline: Duration) -> std::process::ExitStatus {
            match self.try_wait_within(deadline) {
                Ok(status) => status,
                Err(diagnostic) => panic!("{diagnostic}"),
            }
        }

        /// Waits for the child and checks how it exited, never discarding it.
        fn expect_clean_exit(&mut self) {
            let identity = self.identity();
            let status = self.wait_within(CHILD_TIMEOUT);
            assert!(
                status.success(),
                "{identity} exited with {status}; child stderr:\n{}",
                self.stderr_tail()
            );
        }

        fn finish(mut self) {
            // A child that already exited must be reported as such: letting the
            // write fail would raise a pipe error that hides the original failure.
            if let Ok(Some(status)) = self.child.try_wait() {
                panic!(
                    "{} exited before it could be released ({status}); child stderr:\n{}",
                    self.identity(),
                    self.stderr_tail()
                );
            }
            let identity = self.identity();
            if let Err(error) = self.try_send("release") {
                // Compose one message: the send error is the original symptom, so it
                // must survive whatever the child did next.
                match self.try_wait_within(CHILD_TIMEOUT) {
                    Ok(status) => panic!(
                        "{identity} could not be released ({error}); it exited with {status}; \
                         child stderr:\n{}",
                        self.stderr_tail()
                    ),
                    // `timed_out` already opens with this child's identity, so the
                    // prefix only names it once.
                    Err(timed_out) => panic!(
                        "the release command failed ({error}), and {timed_out}"
                    ),
                }
            }
            self.expect_clean_exit();
        }
    }

    /// How a competing open may legitimately lose.
    #[derive(Debug, PartialEq, Eq)]
    enum LoserRefusal {
        /// The winner's record was already complete and classifies live
        /// (`LockObservation::live_refusal`).
        LiveOwner,
        /// The loser collided with the winner inside the claim itself, before any
        /// record existed to classify: `observe_lock` found no file or an empty
        /// one, `open_released_lock_exclusively` hit a sharing violation, or
        /// `create_new`/verify-after-write found the winner's record already in
        /// place. All of those surface as "another session … at the same time".
        SameTimeClaim,
    }

    /// Classifies a competing open's refusal from the production wording, so only
    /// an ownership exclusion can satisfy the race test. Invalid lock states are
    /// rejected *before* the accepted forms, because their messages quote the lock
    /// content and could otherwise smuggle in an accepted sentence.
    fn classify_loser_refusal(line: &str) -> Result<LoserRefusal, String> {
        let Some(body) = line.strip_prefix("refused:") else {
            return Err(format!("not a refusal at all: {line}"));
        };
        let lowered = body.to_ascii_lowercase();
        for invalid in INVALID_STATE_MARKERS {
            if lowered.contains(invalid) {
                return Err(format!(
                    "refused for an invalid lock state ({invalid}), not for ownership: {body}"
                ));
            }
        }
        if body.contains(LIVE_OWNER_PHRASE) {
            return Ok(LoserRefusal::LiveOwner);
        }
        if SAME_TIME_PHRASES.iter().any(|phrase| body.contains(phrase)) {
            return Ok(LoserRefusal::SameTimeClaim);
        }
        Err(format!(
            "refused for a reason that proves no ownership exclusion: {body}"
        ))
    }

    fn require_loser_refusal(line: &str, stderr: &str) {
        if let Err(reason) = classify_loser_refusal(line) {
            panic!("the losing open was not excluded for ownership: {reason}; child stderr:\n{stderr}");
        }
    }

    /// Asserts `actual` is exactly one generation past `previous`.
    ///
    /// `ProjectState::open` publishes the fence epoch exactly once per successful
    /// open (`project.rs:1383`, and `:1453` for create) with a single
    /// `UPDATE project_fence SET epoch = epoch + 1` (`:2203-2225`). It publishes
    /// *before* `model3d_import::recover` and `jobs::recover`, so a failed open can
    /// leave an increment behind — which is why every call site is an open that
    /// returned `Ok` with no other open possible in between. If either premise ever
    /// fails, that site must assert `>` instead; none does today.
    fn assert_next_generation(actual: i64, previous: i64, what: &str) {
        assert!(
            actual == previous + 1,
            "{what}: expected exactly one generation past {previous}, got {actual}"
        );
    }

    fn project_root(directory: &tempfile::TempDir) -> PathBuf {
        directory.path().join("ProcessProject")
    }

    /// Create the project and release it, so a child can claim the lock cleanly.
    fn prepared_project(directory: &tempfile::TempDir) -> (PathBuf, i64) {
        let root = project_root(directory);
        let project = ProjectState::create(&root, "Process Project").unwrap();
        let epoch = project.fence_epoch();
        project.release_lock().unwrap();
        drop(project);
        // Remove the released record so the child claims with `create_new` (the
        // handle shape a fresh project gives, which shares read/write/delete).
        // Leaving the empty record would make the child take the exclusive
        // released-file path, and the parent could no longer strand it.
        let _ = std::fs::remove_file(root.join(".nexora.lock"));
        (root, epoch)
    }

    /// Leave the lock exactly as a crashed process would: a valid record naming a
    /// PID no process can have, so the production classifier calls it `Stale`.
    fn strand_lock(root: &Path) {
        let path = root.join(".nexora.lock");
        let raw = std::fs::read(&path).expect("a child holds a lock record");
        let mut record: serde_json::Value = serde_json::from_slice(&raw).expect("valid JSON");
        record["pid"] = serde_json::json!(STRANDED_PID);
        std::fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    }

    fn persisted_epoch(project: &ProjectState) -> i64 {
        project
            .with_db(|db| {
                db.query_row("SELECT epoch FROM project_fence WHERE id = 1", [], |row| {
                    row.get(0)
                })
            })
            .unwrap()
    }

    /// A: a live owner in another process is never displaced, publishes nothing
    /// new, and keeps working.
    #[test]
    fn a_live_owner_in_another_process_excludes_a_second_open() {
        let directory = tempfile::tempdir().unwrap();
        let (root, created_epoch) = prepared_project(&directory);
        let mut owner = ChildProcess::spawn(&root, "hold");
        let owner_epoch = owner.expect_opened();
        assert_next_generation(owner_epoch, created_epoch, "the child's open publishes the next generation");

        let refusal = ProjectState::open(&root)
            .err()
            .expect("a live owner in another process must not be displaced");
        let text = refusal.to_string();
        assert!(
            text.contains(LIVE_OWNER_PHRASE),
            "the parent must be refused by the live-owner classification, got {text}"
        );

        owner.send("fence");
        let line = owner.next_line();
        let persisted: i64 = line
            .strip_prefix("fence:")
            .unwrap_or_else(|| panic!("expected a fence epoch, got {line}"))
            .parse()
            .unwrap();
        assert_eq!(persisted, owner_epoch, "a refused open publishes nothing");

        owner.send("mutate:pack-live");
        let line = owner.next_line();
        assert!(
            line.starts_with("mutate:ok:"),
            "the live owner must still mutate, got {line}"
        );
        owner.finish();
    }

    /// B: a genuinely dead owner process is classified `Stale` by the real
    /// classifier, taken over by a normal open, and the new epoch is newer.
    #[test]
    fn a_dead_owner_process_is_taken_over() {
        let directory = tempfile::tempdir().unwrap();
        let (root, created_epoch) = prepared_project(&directory);
        let mut owner = ChildProcess::spawn(&root, "hold");
        let owner_epoch = owner.expect_opened();
        assert_next_generation(owner_epoch, created_epoch, "the child's open publishes the next generation");

        owner.child.kill().expect("the owner process is terminated");
        owner.child.wait().expect("the owner process is reaped");

        let successor = ProjectState::open(&root)
            .expect("a dead owner's lock is taken over by the normal open path");
        let successor_epoch = successor.fence_epoch();
        assert_next_generation(successor_epoch, owner_epoch, "the takeover publishes the next generation");
        assert_eq!(persisted_epoch(&successor), successor_epoch);

        let pack = plan_pack(&successor, &pack_spec("pack-after-death"))
            .expect("the new owner performs an authorized mutation");
        assert_eq!(pack.pack_id, "pack-after-death");
    }

    /// C: the displaced owner is still alive. Its cached epoch cannot change pack
    /// rows or queue a job, even though it keeps a working database handle.
    #[test]
    fn a_retired_owner_process_cannot_write_after_takeover() {
        let directory = tempfile::tempdir().unwrap();
        let (root, _created_epoch) = prepared_project(&directory);
        // One pack the retired owner can try to claim from, created before it holds
        // the lock so the claim reaches the fence instead of a revision mismatch.
        let setup = ProjectState::open(&root).unwrap();
        let pack = plan_pack(&setup, &pack_spec("pack-retired")).unwrap();
        let member = format!("{}-img", pack.pack_id);
        setup.release_lock().unwrap();
        drop(setup);
        let _ = std::fs::remove_file(root.join(".nexora.lock"));

        let mut retired = ChildProcess::spawn(&root, "hold");
        let retired_epoch = retired.expect_opened();

        // Controlled test-only displacement: the live owner is still running, its
        // record now names a provably dead owner, so the production classifier
        // reports Stale and a normal open takes it over.
        strand_lock(&root);
        let successor = ProjectState::open(&root).expect("the stranded lock is taken over");
        let successor_epoch = successor.fence_epoch();
        assert_next_generation(successor_epoch, retired_epoch, "the takeover publishes the next generation");

        // The successor's exact record, captured while it holds the lock: the
        // retired process's drop must leave these bytes untouched.
        let successor_record = std::fs::read(root.join(".nexora.lock"))
            .expect("the successor's record is readable while it holds the lock");
        let successor_owner: serde_json::Value =
            serde_json::from_slice(&successor_record).expect("the successor wrote valid JSON");
        let successor_pid = successor_owner
            .get("pid")
            .and_then(|pid| pid.as_u64())
            .expect("the successor's record names its pid");
        assert_ne!(
            successor_pid,
            u64::from(STRANDED_PID),
            "the takeover replaced the stranded record with the successor's own"
        );

        // The entry ownership check refuses first (non-atomic, by design), and the
        // SQL fence is proven independently by the claim below, so this assertion
        // pins the entry check specifically.
        retired.send("mutate:pack-retired");
        let line = retired.next_line();
        assert!(
            line.contains("plan_pack: this session no longer owns the project"),
            "the retired process must be refused by the entry ownership check, got {line}"
        );

        // `claim_member_for_dispatch` has no entry check, so this is the SQL epoch
        // predicate itself refusing a retired session's write.
        retired.send(&format!("claim:{}:{}:{}", pack.pack_id, member, pack.revision));
        let line = retired.next_line();
        assert!(
            line.starts_with("claim:err:") && line.contains("ownership was taken over"),
            "the SQL fence must refuse a retired claim, got {line}"
        );

        let job = uuid::Uuid::now_v7();
        retired.send(&format!("job:{job}"));
        let line = retired.next_line();
        assert!(
            line.starts_with("job:err:") && line.contains("ownership was taken over"),
            "a retired process must not queue a job, got {line}"
        );
        let queued: i64 = successor
            .with_db(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM jobs WHERE job_id=?1",
                    rusqlite::params![job.to_string()],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(queued, 0, "the refused insert left no queued job behind");
        retired.finish();

        // The retired process's drop ran its release path against a lock file name
        // that now belongs to the successor. Production re-reads and compares the
        // record before truncating, so the successor's claim must survive intact:
        // byte-for-byte, exactly as the successor wrote it.
        let after_release = std::fs::read(root.join(".nexora.lock"))
            .expect("the successor's lock record still exists after the retired release");
        assert_eq!(
            after_release, successor_record,
            "the retired process's release must not alter the successor's record"
        );
        let survivor: serde_json::Value = serde_json::from_slice(&after_release)
            .expect("the survivor's record is still valid JSON");
        assert_eq!(
            survivor.get("pid").and_then(|pid| pid.as_u64()),
            Some(successor_pid),
            "the surviving record still names the successor"
        );
        assert_eq!(
            successor.fence_epoch(),
            successor_epoch,
            "the successor still holds the same generation after the retired release"
        );
        assert_eq!(
            persisted_epoch(&successor),
            successor_epoch,
            "the persisted generation did not move either"
        );

        // A fresh open is refused as a live owner only while the successor's record
        // is intact and its process is alive.
        let third = ProjectState::open(&root)
            .err()
            .expect("the survivor's lock must still exclude a third open");
        assert!(
            third.to_string().contains(LIVE_OWNER_PHRASE),
            "the surviving lock still classifies as a live owner, got {third}"
        );

        let after = plan_pack(&successor, &pack_spec("pack-successor-after-release"))
            .expect("the survivor performs an authorized plan after the retired release");
        assert_eq!(after.pack_id, "pack-successor-after-release");
    }

    /// D: two processes released by the same barrier race for one generation.
    /// Exactly one is admitted; epochs stay strictly monotonic across generations.
    #[test]
    fn two_processes_racing_publish_one_generation() {
        let directory = tempfile::tempdir().unwrap();
        let (root, created_epoch) = prepared_project(&directory);
        let mut first = ChildProcess::spawn(&root, "race");
        let mut second = ChildProcess::spawn(&root, "race");

        // Barrier: both children are blocked on their stdin line, so the release
        // is what starts the race — no sleeps, no ordering assumption.
        first.send("go");
        second.send("go");

        let first_line = first.next_line();
        let second_line = second.next_line();
        let opened = [&first_line, &second_line]
            .iter()
            .filter(|line| line.starts_with("opened:"))
            .count();
        assert_eq!(
            opened, 1,
            "exactly one process may acquire the generation, got {first_line} / {second_line}"
        );

        let first_won = first_line.starts_with("opened:");
        let (winner_line, loser_line) = if first_won {
            (&first_line, &second_line)
        } else {
            (&second_line, &first_line)
        };
        // Accepted: the live-owner refusal, or the claim's own "another session …
        // at the same time" collision. Rejected: any invalid lock state. Test A
        // pins the live-owner path deterministically; this test only has to prove
        // the loser was excluded for ownership, never for a broken lock.
        require_loser_refusal(
            loser_line,
            &if first_won {
                second.stderr_tail()
            } else {
                first.stderr_tail()
            },
        );
        let winner_epoch: i64 = winner_line
            .trim_start_matches("opened:")
            .parse()
            .expect("an epoch number");
        assert_next_generation(
            winner_epoch,
            created_epoch,
            "the winner publishes the next generation",
        );

        let (winner, mut loser) = if first_won {
            (first, second)
        } else {
            (second, first)
        };
        winner.finish();
        // The loser is expected to have exited after reporting; check that rather
        // than discarding its status.
        loser.expect_clean_exit();

        let next = ProjectState::open(&root).expect("the project reopens after the race");
        assert_next_generation(
            next.fence_epoch(),
            winner_epoch,
            "the open after the race publishes the next generation",
        );
    }

    /// The refusal classifier accepts only the two production ownership
    /// exclusions and rejects every invalid lock state, including messages that
    /// quote lock content and happen to contain an accepted sentence.
    #[test]
    fn loser_refusal_classifier_accepts_only_ownership_exclusions() {
        let live = "refused:project locked by pid 4242 on mak since 1 (the process is still running) \
                    (C:\\work\\.nexora.lock). A live owner cannot be taken over, with or without a \
                    confirmation: close that Nexora session (or quit it) so it releases the lock, \
                    then open the project here.";
        assert_eq!(classify_loser_refusal(live), Ok(LoserRefusal::LiveOwner));

        for message in SAME_TIME_PHRASES {
            assert_eq!(
                classify_loser_refusal(&format!("refused:{message}")),
                Ok(LoserRefusal::SameTimeClaim),
                "{message}"
            );
        }
        // The whitelist is exact, not a "another session … same time" shape test.
        assert!(
            classify_loser_refusal(
                "refused:another session is reading the lock at the same time"
            )
            .is_err(),
            "an unrelated same-time message must not pass"
        );

        let corrupt = "refused:the project lock content cannot be verified (the lock content cannot \
                       be parsed: expected value at line 1 column 1) (C:\\work\\.nexora.lock). It is \
                       not taken over automatically; taking it over requires the recovery \
                       confirmation abc";
        let unverifiable = "refused:the project lock was written by other pid 7 on another host, so \
                            this instance cannot verify whether its owner is still running \
                            (C:\\work\\.nexora.lock). It is not taken over automatically";
        let unavailable = "refused:C:\\work\\.nexora.lock cannot be read (os error 5); refusing to \
                           open or overwrite it";
        // An invalid state wins over any accepted sentence the message also quotes.
        let smuggle = "refused:the project lock content cannot be verified (corrupt) (C:\\work\\.nexora.lock). \
                       A live owner cannot be taken over";
        for rejected in [
            corrupt,
            unverifiable,
            unavailable,
            smuggle,
            "refused:",
            "refused:something else entirely",
            "opened:2",
            "ok",
        ] {
            assert!(
                classify_loser_refusal(rejected).is_err(),
                "must reject {rejected}"
            );
        }
    }

    /// The completion deadline is real: a child that reports and then stays alive
    /// is killed and reaped, and the diagnostic names it. No timing assumption is
    /// involved — the child provably never exits by itself.
    #[test]
    fn a_child_that_never_exits_is_killed_at_the_deadline() {
        let directory = tempfile::tempdir().unwrap();
        let (root, _created_epoch) = prepared_project(&directory);
        let mut child = ChildProcess::spawn(&root, "idle");
        let epoch = child.expect_opened();
        assert!(epoch > 0);

        let identity = child.identity();
        // The deadline reports rather than panics, so the test reads the diagnostic
        // directly: no caught panic, no panic hook noise, no partial unwind.
        let text = child
            .try_wait_within(Duration::from_millis(300))
            .expect_err("a child that never exits must not complete");
        assert!(
            text.contains("did not finish within"),
            "the deadline must be reported, got {text}"
        );
        assert!(
            text.contains(&identity),
            "the diagnostic must name the child ({identity}), got {text}"
        );
        assert!(
            text.contains("child stderr:"),
            "the diagnostic must carry the stderr tail, got {text}"
        );

        let status = child
            .child
            .try_wait()
            .expect("the child's status is readable")
            .expect("the deadline path reaped the child");
        assert!(
            !status.success(),
            "a child killed at the deadline cannot report success, got {status}"
        );
    }

    /// R2: a real process reaches the released-record reuse branch. A live owner
    /// holds the file while its record is empty — exactly the state a release leaves
    /// behind — so the second open classifies the lock `Free` and it is the sharing
    /// guard in `open_released_lock_exclusively` (`project.rs:653-670`), not the
    /// classifier, that refuses it: the producer of `SAME_TIME_PHRASES[0]`. The
    /// state is arranged before the second process starts, so nothing here depends
    /// on timing.
    #[test]
    fn a_released_record_held_by_a_live_process_is_refused_by_the_sharing_guard() {
        let directory = tempfile::tempdir().unwrap();
        let (root, _created_epoch) = prepared_project(&directory);
        let mut owner = ChildProcess::spawn(&root, "hold");
        let owner_epoch = owner.expect_opened();

        // Empty the record while the owner still holds the file. `observe_lock` reports
        // this as released; the owner's live handle has to stop the second claimant.
        std::fs::write(root.join(".nexora.lock"), b"")
            .expect("the owner's record can be emptied while it holds the file");

        let mut rival = ChildProcess::spawn(&root, "hold");
        let line = rival.next_line();
        assert_eq!(
            classify_loser_refusal(&line),
            Ok(LoserRefusal::SameTimeClaim),
            "the released-record path must refuse through the sharing guard, got {line}"
        );
        assert!(
            line.contains(SAME_TIME_PHRASES[0]),
            "the refusal must be the sharing-violation wording, got {line}"
        );

        // The refused open published nothing: the owner still holds its generation.
        owner.send("fence");
        let line = owner.next_line();
        let persisted: i64 = line
            .strip_prefix("fence:")
            .unwrap_or_else(|| panic!("expected a fence epoch, got {line}"))
            .parse()
            .unwrap();
        assert_eq!(persisted, owner_epoch, "a sharing refusal publishes nothing");

        rival.expect_clean_exit();
        owner.finish();
    }

    /// The persisted fence epoch, read straight from the test's own database file —
    /// the only way to observe it while no `ProjectState` holds the project.
    fn epoch_on_disk(root: &Path) -> i64 {
        let db = rusqlite::Connection::open_with_flags(
            root.join(crate::project::DATABASE_FILENAME),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .expect("the project database can be read while a session owns it");
        db.query_row("SELECT epoch FROM project_fence WHERE id = 1", [], |row| {
            row.get(0)
        })
        .expect("the fence row exists")
    }

    /// The corrupt-lock path, end to end. An unreadable record must refuse an
    /// ordinary open, must not advance the generation, and may only be displaced by
    /// the documented recovery flow: `diagnose` (read-only) hands out the
    /// confirmation, and `open_scoped_with` takes it in `OpenOptions`. The displaced
    /// session stays alive, so the same test proves the retired owner's entry check,
    /// its SQL fence and its job guard, and that the successor survives its release.
    #[test]
    fn a_corrupt_lock_needs_a_confirmed_forced_takeover() {
        let directory = tempfile::tempdir().unwrap();
        let (root, _created_epoch) = prepared_project(&directory);
        // One pack the retired owner can try to claim from, created before it holds
        // the lock so the claim reaches the fence instead of a revision mismatch.
        let setup = ProjectState::open(&root).unwrap();
        let setup_epoch = setup.fence_epoch();
        let pack = plan_pack(&setup, &pack_spec("pack-corrupt")).unwrap();
        let member = format!("{}-img", pack.pack_id);
        setup.release_lock().unwrap();
        drop(setup);
        let _ = std::fs::remove_file(root.join(".nexora.lock"));

        let mut retired = ChildProcess::spawn(&root, "hold");
        let retired_epoch = retired.expect_opened();
        assert_next_generation(retired_epoch, setup_epoch, "the owner opens the next generation");

        // A truncated record: valid JSON prefix, unparseable as a whole. The owner
        // still holds the file, which is exactly the state a crashed writer leaves.
        std::fs::write(root.join(".nexora.lock"), b"{\"pid\":12,\"host\":")
            .expect("the owner's record can be truncated while it holds the file");

        // A: an ordinary open refuses, and refuses as a lock it cannot verify — not
        // as a live owner and not as a generic error.
        let refusal = ProjectState::open(&root)
            .err()
            .expect("a corrupt lock must refuse an ordinary open");
        assert!(
            matches!(&refusal, crate::project::ProjectError::Lock(_)),
            "a corrupt lock is a blocking lock error, got {refusal}"
        );
        let text = refusal.to_string();
        assert!(
            text.contains("cannot be verified"),
            "the refusal must name the unverifiable lock, got {text}"
        );
        assert!(
            !text.contains(LIVE_OWNER_PHRASE),
            "a corrupt lock must not be reported as a live owner, got {text}"
        );
        assert_eq!(
            epoch_on_disk(&root),
            retired_epoch,
            "a refused open publishes nothing"
        );

        // V1: a forced open with the wrong confirmation fails closed, proving the
        // digest is load-bearing: force alone is never enough.
        let corrupt_bytes = std::fs::read(root.join(".nexora.lock"))
            .expect("the corrupt record is readable");
        let refused_force = ProjectState::open_scoped_with(
            &root,
            None,
            crate::project::OpenOptions {
                force_unlock: true,
                force_unlock_confirmation: Some("wrong confirmation".to_string()),
                create_missing_database: false,
            },
        )
        .err()
        .expect("a forced open with the wrong confirmation must fail");
        let force_text = refused_force.to_string();
        assert!(
            force_text.contains("was not confirmed for this lock"),
            "a mismatched confirmation must be named, got {force_text}"
        );
        assert_eq!(
            std::fs::read(root.join(".nexora.lock")).expect("the record is still readable"),
            corrupt_bytes,
            "a rejected forced takeover changes nothing on disk"
        );
        assert_eq!(
            epoch_on_disk(&root),
            retired_epoch,
            "a rejected forced takeover publishes nothing"
        );

        // B: the documented recovery flow — read-only diagnosis, then a forced open
        // that echoes the confirmation it handed out.
        let diagnosed_bytes = std::fs::read(root.join(".nexora.lock"))
            .expect("the corrupt record is readable before diagnosis");
        let diagnosis = crate::project::diagnose(&root);
        let lock = diagnosis.lock.expect("the corrupt lock is diagnosed");
        assert_eq!(lock.state, "corrupt", "the diagnosis names the state");
        assert!(lock.corrupt && lock.blocking, "a corrupt lock is blocking corruption");
        assert!(
            !lock.confirmation.is_empty(),
            "a takeover confirmation is offered for a corrupt lock"
        );
        assert_eq!(
            std::fs::read(root.join(".nexora.lock")).expect("the record is still readable"),
            diagnosed_bytes,
            "diagnosis is read-only: it must not mutate the record it diagnoses"
        );

        let forced = ProjectState::open_scoped_with(
            &root,
            None,
            crate::project::OpenOptions {
                force_unlock: true,
                force_unlock_confirmation: Some(lock.confirmation.clone()),
                create_missing_database: false,
            },
        )
        .expect("the confirmed forced takeover succeeds");
        let successor_epoch = forced.fence_epoch();
        assert_next_generation(
            successor_epoch,
            retired_epoch,
            "the forced takeover publishes the next generation",
        );
        assert_eq!(epoch_on_disk(&root), successor_epoch);

        // The successor's exact record, captured while it holds the lock.
        let successor_record = std::fs::read(root.join(".nexora.lock"))
            .expect("the successor's record is readable while it holds the lock");
        let successor_pid = serde_json::from_slice::<serde_json::Value>(&successor_record)
            .expect("the successor wrote valid JSON")
            .get("pid")
            .and_then(|pid| pid.as_u64())
            .expect("the successor's record names its pid");

        let member_row = || {
            forced
                .with_db(|db| {
                    db.query_row(
                        "SELECT member_state, job_id FROM pack_members WHERE member_id=?1 AND pack_id=?2",
                        rusqlite::params![member, pack.pack_id],
                        |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
                    )
                })
                .unwrap()
        };
        let member_before = member_row();
        let jobs_before: i64 = forced
            .with_db(|db| {
                db.query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get(0))
            })
            .unwrap();

        // C: the retired session is alive with its cached epoch, and every public
        // write path refuses it.
        retired.send("mutate:pack-corrupt");
        let line = retired.next_line();
        assert!(
            line.contains("plan_pack: this session no longer owns the project"),
            "the retired process must be refused by the entry ownership check, got {line}"
        );

        retired.send(&format!("claim:{}:{}:{}", pack.pack_id, member, pack.revision));
        let line = retired.next_line();
        assert!(
            line.starts_with("claim:err:") && line.contains("ownership was taken over"),
            "the SQL fence must refuse a retired claim, got {line}"
        );

        let job = uuid::Uuid::now_v7();
        // The job carries the retired session's *cached* fence epoch rather than a
        // fresh read: only the SQL epoch predicate can refuse it, so this refusal
        // proves the session's cached epoch is stale.
        retired.send(&format!("job:{job}"));
        let line = retired.next_line();
        assert!(
            line.starts_with("job:err:") && line.contains("ownership was taken over"),
            "a retired process must not queue a job, got {line}"
        );
        let queued: i64 = forced
            .with_db(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM jobs WHERE job_id=?1",
                    rusqlite::params![job.to_string()],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(queued, 0, "the refused insert left no queued job behind");
        let jobs_after: i64 = forced
            .with_db(|db| {
                db.query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get(0))
            })
            .unwrap();
        assert_eq!(
            jobs_after, jobs_before,
            "the refused insert left no job rows of any kind behind"
        );
        assert_eq!(
            member_row(),
            member_before,
            "the refused claim left the member row and its job linkage untouched"
        );

        // D: the retired release must not disturb the successor.
        retired.finish();
        let after_release = std::fs::read(root.join(".nexora.lock"))
            .expect("the successor's lock record still exists after the retired release");
        assert_eq!(
            after_release, successor_record,
            "the retired process's release must not alter the successor's record"
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&after_release)
                .expect("the survivor's record is still valid JSON")
                .get("pid")
                .and_then(|pid| pid.as_u64()),
            Some(successor_pid),
            "the surviving record still names the successor"
        );
        assert_eq!(forced.fence_epoch(), successor_epoch);
        assert_eq!(epoch_on_disk(&root), successor_epoch);

        let third = ProjectState::open(&root)
            .err()
            .expect("the survivor's lock must still exclude a third open");
        assert!(
            third.to_string().contains(LIVE_OWNER_PHRASE),
            "the surviving lock classifies as a live owner, got {third}"
        );

        let after = plan_pack(&forced, &pack_spec("pack-after-force"))
            .expect("the successor performs an authorized plan after the forced takeover");
        assert_eq!(after.pack_id, "pack-after-force");
    }

    /// An unreadable lock classifies `Unavailable` through the real diagnosis and
    /// refuses an ordinary open without changing anything. Here the "unreadable"
    /// state is a directory sitting where the lock file belongs: `fs::read` really
    /// fails on it, so `observe_lock` really sees an IO error — nothing is mocked.
    /// (Permission-based unreadability would need Windows ACL changes outside what
    /// this test is allowed to touch, so this deterministic fixture covers the same
    /// production branch instead.)
    #[test]
    fn an_unreadable_lock_is_classified_unavailable_and_refuses() {
        let directory = tempfile::tempdir().unwrap();
        let (root, created_epoch) = prepared_project(&directory);
        // A directory where the lock file belongs: bytes cannot be read, so the
        // classifier sees an IO error rather than a record.
        std::fs::create_dir(root.join(".nexora.lock"))
            .expect("the lock path can hold a directory");

        let diagnosis = crate::project::diagnose(&root);
        let lock = diagnosis.lock.expect("the unreadable lock is diagnosed");
        assert_eq!(lock.state, "unavailable", "the diagnosis names the state");
        assert!(
            lock.corrupt,
            "an unreadable lock is marked corrupt (its holder cannot be verified)"
        );
        assert!(lock.blocking, "an unavailable lock blocks an ordinary open");
        assert!(
            lock.confirmation.is_empty(),
            "nothing readable means nothing to confirm"
        );

        let refusal = ProjectState::open(&root)
            .err()
            .expect("an unreadable lock must refuse an ordinary open");
        assert!(
            matches!(&refusal, crate::project::ProjectError::Lock(_)),
            "an unreadable lock is a blocking lock error, got {refusal}"
        );
        let text = refusal.to_string();
        assert!(
            text.contains("cannot be read"),
            "the refusal must name the unreadable lock, got {text}"
        );
        assert!(
            text.contains("refusing to open or overwrite"),
            "the refusal must state that it changes nothing, got {text}"
        );
        assert!(
            !text.contains(LIVE_OWNER_PHRASE),
            "an unreadable lock must not be reported as a live owner, got {text}"
        );
        assert_eq!(
            epoch_on_disk(&root),
            created_epoch,
            "a refused open publishes nothing"
        );
        assert!(
            root.join(".nexora.lock").is_dir(),
            "the failed open left the lock path alone"
        );

        // The same refusal through a second OS process: it must be an invalid
        // lock state, never an ownership exclusion.
        let mut other = ChildProcess::spawn(&root, "hold");
        let line = other.next_line();
        assert!(
            line.starts_with("refused:"),
            "a second process must also be refused, got {line}"
        );
        assert!(
            classify_loser_refusal(&line).is_err(),
            "an unavailable lock must not count as an ownership exclusion, got {line}"
        );
        other.expect_clean_exit();
    }
}

// ── Tests: the recovery gate ─────────────────────────────────────────────
//
// `recover_expired` is the pack driver's only ownership proof: no pack write
// asks who owns the project. These tests drive the real `advance_pack` against
// real persistence, and displace this session's lock record the way a takeover
// does (the bytes on disk stop being ours) to make recovery fail without a
// seam, a sleep or a timing assumption. The control runs the same production
// call the old discarded result let the pass reach.
#[cfg(test)]
mod advance_pack_recovery_tests {
    use super::*;
    use crate::hardware::HardwareSnapshot;
    use crate::jobs::JobError;
    use crate::providers::{HealthState, ProviderRegistry};
    use std::path::PathBuf;

    struct Parts {
        _server: test_support::MockHttpServer,
        config: crate::image_generation::ImageProviderConfig,
        registry: ProviderRegistry,
        snapshot: HardwareSnapshot,
    }

    fn parts() -> Parts {
        let (server, config, _evidence) = crate::image_generation::verified_local_probe_for_tests(None);
        let mut registry = ProviderRegistry::phase6(true).unwrap();
        registry
            .set_local_a1111_state(true, HealthState::Healthy, None)
            .unwrap();
        Parts {
            _server: server,
            config,
            registry,
            snapshot: HardwareSnapshot::unknown(),
        }
    }

    fn ctx(parts: &Parts) -> PackDispatchContext<'_> {
        PackDispatchContext {
            registry: &parts.registry,
            snapshot: &parts.snapshot,
            image_config: &parts.config,
            blender_manual_executable: None,
        }
    }

    fn project() -> (tempfile::TempDir, ProjectState) {
        let directory = tempfile::tempdir().unwrap();
        let project =
            ProjectState::create(&directory.path().join("AdvancePackRecovery"), "AdvancePackRecovery")
                .unwrap();
        (directory, project)
    }

    /// Member ids are globally unique (`pack_members.member_id`), so the
    /// fixture derives them from the pack id: two packs in one project must not
    /// collide.
    fn member_id(pack_id: &str) -> String {
        format!("{pack_id}-img-1")
    }

    fn spec(pack_id: &str) -> PackSpec {
        PackSpec {
            pack_id: pack_id.into(),
            goal: format!("starter pack {pack_id}"),
            style: StyleSpec::default(),
            reference_ids: vec![],
            pack_approval_required: false,
            members: vec![MemberSpec {
                member_id: member_id(pack_id),
                capability: "image".into(),
                prompt: "a game asset for the pack".into(),
                required: true,
                depends_on: vec![],
                optional_depends_on: vec![],
                style_override: BTreeMap::new(),
                approval_required: false,
                max_attempts: None,
            }],
        }
    }

    fn planned(project: &ProjectState, pack_id: &str) -> PackPlan {
        plan_pack(project, &spec(pack_id)).unwrap()
    }

    /// The lock record this session's ownership proof is read from.
    fn lock_path(project: &ProjectState) -> PathBuf {
        project.root.join(".nexora.lock")
    }

    /// Replace this session's lock record with bytes that prove nothing, and
    /// return the original so a caller can restore ownership for a retry.
    fn displace_lock(project: &ProjectState) -> Vec<u8> {
        let path = lock_path(project);
        let original = std::fs::read(&path).expect("an open session holds a lock record");
        std::fs::write(&path, b"{ \"not\": \"this session's lock\" }\n").unwrap();
        assert!(
            !project.owns_project_lock(),
            "the displacement must be observable as lost ownership"
        );
        original
    }

    /// Leave the project lock exactly as a crashed process would: a valid record
    /// whose owner is provably gone (a PID that cannot be running). This is the
    /// state `LockState::Stale` classifies, so the next `ProjectState::open`
    /// takes it over through the production claim — no force flag, no
    /// confirmation string, no direct fence write.
    fn strand_lock_with_a_dead_owner(project: &ProjectState) {
        let path = lock_path(project);
        let raw = std::fs::read(&path).expect("an open session holds a lock record");
        let mut record: serde_json::Value =
            serde_json::from_slice(&raw).expect("the lock record is valid JSON");
        record["pid"] = serde_json::json!(4_000_000_000u32);
        std::fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
        assert!(
            !project.owns_project_lock(),
            "the stranded record must read as lost ownership"
        );
    }

    /// Read the persisted fence epoch (not the session's cached value).
    fn persisted_epoch(project: &ProjectState) -> i64 {
        project
            .with_db(|db| {
                db.query_row("SELECT epoch FROM project_fence WHERE id = 1", [], |row| {
                    row.get(0)
                })
            })
            .unwrap()
    }

    /// Render one identifier as a quoted SQLite identifier: surrounded by `"`,
    /// with every embedded `"` doubled.
    ///
    /// Rendering only — it deliberately accepts whatever it is given, so `we"ird`
    /// becomes `"we""ird"` and stays exactly one token. Validation lives in
    /// [`identifier`], which is the entry point for everything interpolated into a
    /// statement.
    fn quote_identifier(name: &str) -> String {
        format!("\"{}\"", name.replace('"', "\"\""))
    }

    /// A schema-derived identifier, validated and then quoted, ready to be
    /// interpolated into a statement. Nothing is trimmed, normalised or rewritten:
    /// the statement names exactly what the schema reports.
    ///
    /// Accepted: any non-empty name without NUL or control characters. That
    /// includes spaces (`` `with space` ``), reserved words (`` `order` ``, `` `from` ``,
    /// `` `group` ``, `` `select` ``), punctuation and embedded double quotes
    /// (`` `we"ird` ``), leading digits, and ordinary non-ASCII text (`` `π value` ``,
    /// `` `资产` ``, emoji). None of those are reasons to reject a name — SQLite allows
    /// them inside a quoted identifier, and the quoting keeps each one a single
    /// token.
    ///
    /// Rejected loudly, naming the reason and the offending name:
    /// - the empty name, which would render as `""` and name nothing;
    /// - U+0000, which SQLite cannot carry in a statement: a NUL ends the SQL text,
    ///   so the statement would be silently truncated at that point;
    /// - other control characters (C0, DEL, C1). They are legal inside a quoted
    ///   identifier but make a statement ambiguous when logged, diffed or copied,
    ///   and no schema here uses them: deliberately unsupported, never sanitised.
    ///
    /// The contract is rejected-or-verbatim; there is no third outcome, so a guard
    /// can never produce a truncated or ambiguous statement.
    fn identifier(name: &str) -> String {
        assert!(!name.is_empty(), "empty schema identifier");
        assert!(
            !name.contains('\u{0}'),
            "schema identifier {name:?} contains NUL, which would truncate the statement"
        );
        assert!(
            !name.chars().any(char::is_control),
            "schema identifier {name:?} contains a control character, which this helper does not support"
        );
        quote_identifier(name)
    }

    /// One column value tagged with its SQLite storage class: `text:'1'`,
    /// `integer:1`, `null:NULL`, `blob:X'00'`. `typeof` + `quote` is used instead
    /// of `CAST(.. AS TEXT)` so two states differing only in storage class stay
    /// distinguishable, and so text/blob literals are escaped rather than
    /// concatenated raw.
    fn value_expression(column: &str) -> String {
        let quoted = identifier(column);
        format!("typeof({quoted}) || ':' || quote({quoted})")
    }

    /// Every persisted column of the pack row and its member rows, read from
    /// the live schema rather than a hand-maintained list, so a column added by
    /// a later migration is covered without editing this helper.
    ///
    /// Each row starts with its table name so plan and member rows can never be
    /// confused, every value carries its storage class so NULL, empty text and
    /// the integer 0 stay distinct, and rows are ordered by identity/position
    /// rather than insertion order.
    ///
    /// Only the storage classes the suite proves are accepted: `TEXT` and
    /// `INTEGER` exist in these tables today, and a later `REAL`/`BLOB` column
    /// panics here until someone decides what its fingerprint must be.
    fn fingerprint(project: &ProjectState, pack_id: &str) -> Vec<Vec<Option<String>>> {
        project
            .with_db(|db| {
                let mut rows = Vec::new();
                for (table, order) in [
                    ("pack_plans", "ORDER BY pack_id"),
                    ("pack_members", "ORDER BY position, member_id"),
                ] {
                    let columns = columns_of(db, table)?;
                    for (column, declared_type) in &columns {
                        assert!(
                            matches!(declared_type.as_str(), "TEXT" | "INTEGER"),
                            "{table}.{column} has declared type {declared_type:?}, which this fingerprint \
                             does not cover yet: prove a representation for that storage class first"
                        );
                    }
                    let projection = columns
                        .iter()
                        .map(|(column, _)| value_expression(column))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let sql = format!(
                        "SELECT {projection} FROM {} WHERE pack_id=?1 {order}",
                        identifier(table)
                    );
                    let mut statement = db.prepare(&sql)?;
                    let mut query = statement.query(rusqlite::params![pack_id])?;
                    while let Some(row) = query.next()? {
                        let mut values = Vec::with_capacity(columns.len() + 1);
                        values.push(Some(table.to_string()));
                        for index in 0..columns.len() {
                            values.push(row.get::<_, Option<String>>(index)?);
                        }
                        rows.push(values);
                    }
                }
                Ok(rows)
            })
            .unwrap()
    }

    /// The live columns and declared types of one pack table, from SQLite itself.
    fn columns_of(
        db: &rusqlite::Connection,
        table: &str,
    ) -> rusqlite::Result<Vec<(String, String)>> {
        let mut statement =
            db.prepare(&format!("PRAGMA table_info({})", identifier(table)))?;
        let mut query = statement.query([])?;
        let mut columns = Vec::new();
        while let Some(row) = query.next()? {
            let name = row.get::<_, String>(1)?;
            let declared_type = row.get::<_, String>(2)?.to_ascii_uppercase();
            columns.push((name, declared_type));
        }
        Ok(columns)
    }

    fn job_count(project: &ProjectState) -> i64 {
        project
            .with_db(|db| db.query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get(0)))
            .unwrap()
    }

    #[test]
    fn recovery_success_still_advances_the_pack() {
        let (_directory, project) = project();
        let parts = parts();
        let pack = planned(&project, "pack-rec-ok");

        let outcome = advance_pack(&project, &pack.pack_id, &ctx(&parts))
            .expect("a recovery that succeeds must not fail the pack pass");

        assert_eq!(
            outcome.dispatched.len(),
            1,
            "the eligible member still dispatches"
        );
        let after = load_pack(&project, &pack.pack_id).unwrap().unwrap();
        let member = after
            .members
            .iter()
            .find(|member| member.member_id == member_id(&pack.pack_id))
            .unwrap();
        assert!(member.job_id.is_some(), "the member keeps its job link");
        assert_ne!(
            member.member_state,
            MemberState::Planned,
            "the member left the planned state"
        );
        assert_eq!(job_count(&project), 1, "exactly one job row exists");
    }

    #[test]
    fn a_failed_recovery_is_reported_with_its_original_cause() {
        let (_directory, project) = project();
        let parts = parts();
        let pack = planned(&project, "pack-rec-err");
        let _original = displace_lock(&project);

        let error = advance_pack(&project, &pack.pack_id, &ctx(&parts))
            .expect_err("a recovery this pass cannot perform must fail it");

        assert_eq!(
            error.to_string(),
            format!(
                "job recovery failed before advancing pack {}: {}",
                pack.pack_id,
                JobError::NotProjectOwner
            ),
            "the original recovery error is preserved, not translated"
        );
        assert_eq!(
            load_pack(&project, &pack.pack_id).unwrap().unwrap().state,
            PackState::Planned,
            "the pack did not move"
        );
    }

    #[test]
    fn a_failed_recovery_writes_nothing_and_dispatches_nothing() {
        let (_directory, project) = project();
        let parts = parts();
        let pack = planned(&project, "pack-rec-writes");
        let before = fingerprint(&project, &pack.pack_id);
        let jobs_before = job_count(&project);
        let _original = displace_lock(&project);

        let error = advance_pack(&project, &pack.pack_id, &ctx(&parts)).unwrap_err();

        assert!(error.to_string().contains("job recovery failed"));
        assert_eq!(
            fingerprint(&project, &pack.pack_id),
            before,
            "no pack or member column may move on a refused pass"
        );
        assert_eq!(jobs_before, 0, "the fixture starts with no jobs");
        assert_eq!(job_count(&project), 0, "no dispatch may create a job");
    }

    #[test]
    fn a_failed_recovery_leaves_unrelated_packs_untouched() {
        let (_directory, project) = project();
        let parts = parts();
        let refused = planned(&project, "pack-rec-a");
        let unrelated = planned(&project, "pack-rec-b");
        let refused_before = fingerprint(&project, &refused.pack_id);
        let unrelated_before = fingerprint(&project, &unrelated.pack_id);
        let _original = displace_lock(&project);

        assert!(advance_pack(&project, &refused.pack_id, &ctx(&parts)).is_err());

        assert_eq!(
            fingerprint(&project, &refused.pack_id),
            refused_before,
            "the refused pack is untouched"
        );
        assert_eq!(
            fingerprint(&project, &unrelated.pack_id),
            unrelated_before,
            "an unrelated pack is untouched"
        );
        assert_eq!(job_count(&project), 0);
    }

    #[test]
    fn a_pass_refused_by_a_failed_recovery_succeeds_once_ownership_returns() {
        let (_directory, project) = project();
        let parts = parts();
        let pack = planned(&project, "pack-rec-retry");
        let original = displace_lock(&project);

        let error = advance_pack(&project, &pack.pack_id, &ctx(&parts))
            .expect_err("the displaced session cannot recover");
        assert!(error.to_string().contains("job recovery failed"));
        assert_eq!(job_count(&project), 0, "the refused pass dispatched nothing");

        std::fs::write(lock_path(&project), &original).unwrap();
        assert!(
            project.owns_project_lock(),
            "ownership is restored before the retry"
        );

        let outcome = advance_pack(&project, &pack.pack_id, &ctx(&parts))
            .expect("the same pass succeeds once ownership returns");
        assert_eq!(outcome.dispatched.len(), 1);
        assert_eq!(job_count(&project), 1, "exactly one job row exists");
    }

    #[test]
    fn a_settled_pack_still_returns_its_outcome_after_a_successful_recovery() {
        let (_directory, project) = project();
        let parts = parts();
        let pack = planned(&project, "pack-rec-settled");
        cancel_pack(&project, &pack.pack_id).unwrap();

        let outcome = advance_pack(&project, &pack.pack_id, &ctx(&parts))
            .expect("a settled pack still returns its outcome");

        assert_eq!(outcome.pack_id, pack.pack_id);
        assert_eq!(outcome.pack_state, "cancelled");
        assert!(outcome.dispatched.is_empty());
        assert!(outcome.deferred.is_empty());
        assert_eq!(job_count(&project), 0);
    }

    /// Control: where the discarded `let _ = …` let the pass go next. With this
    /// session's lock displaced — the exact state in which recovery fails —
    /// `dispatch_member`, the call `advance_pack` reaches below its recovery
    /// line, creates a job and claims a member with no ownership proof at all.
    /// The gate is the propagation, not a guard inside the dispatch path.
    #[test]
    fn a_discarded_recovery_would_still_dispatch_from_pack_rows() {
        let (_directory, project) = project();
        let parts = parts();
        let pack = planned(&project, "pack-rec-control");
        let _original = displace_lock(&project);

        assert!(
            crate::jobs::recover_expired(&project).is_err(),
            "recovery must be blocked before the control runs"
        );
        // What the old code did next: drop the error and dispatch anyway.
        let dispatched = dispatch_member(
            &project,
            &pack.pack_id,
            &member_id(&pack.pack_id),
            &ctx(&parts),
        )
            .expect("the dispatch path has no ownership gate of its own");
        assert!(
            matches!(dispatched, MemberDispatch::Dispatched { .. }),
            "the discarded-error path dispatches from rows another session owns"
        );
        assert_eq!(
            job_count(&project),
            1,
            "a job row is created without any ownership proof"
        );
    }

    /// A savepoint that rolls back when it leaves scope — including while the
    /// test is unwinding from a failed assertion — so an identity mutation cannot
    /// leave the fixture re-keyed for the rest of the test.
    struct Savepoint<'a> {
        project: &'a ProjectState,
        name: &'static str,
    }

    impl<'a> Savepoint<'a> {
        fn open(project: &'a ProjectState, name: &'static str) -> Self {
            project
                .with_db(|db| {
                    db.execute(&format!("SAVEPOINT {}", identifier(name)), [])
                })
                .unwrap();
            Savepoint { project, name }
        }
    }

    impl Drop for Savepoint<'_> {
        fn drop(&mut self) {
            // Rollback, not release: the mutation existed only to be observed.
            // Best effort — a failure here still leaves a temp project behind —
            // and never a panic from inside a drop while unwinding.
            let rollback = format!(
                "ROLLBACK TO {0}; RELEASE {0}",
                identifier(self.name)
            );
            let project = self.project;
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = project.with_db(|db| db.execute_batch(&rollback));
            }));
        }
    }

    /// A-1: schema identifiers are quoted before they reach a statement, so a
    /// keyword or an embedded quote stays an ordinary name, and a name that cannot
    /// be quoted fails loudly rather than being skipped.
    #[test]
    fn schema_identifiers_are_quoted_before_interpolation() {
        let (_directory, project) = project();
        project
            .with_db(|db| {
                db.execute_batch(
                    "CREATE TABLE hostile_names (\"order\" TEXT, \"we\"\"ird\" TEXT, \"from\" INTEGER); \
                     INSERT INTO hostile_names VALUES ('a', 'b', 1);",
                )
            })
            .unwrap();

        assert_eq!(identifier("order"), "\"order\"");
        assert_eq!(identifier("we\"ird"), "\"we\"\"ird\"");
        assert_eq!(identifier("pack_members"), "\"pack_members\"");
        assert!(
            std::panic::catch_unwind(|| identifier("bad\u{0}name")).is_err(),
            "a name that cannot be quoted must fail loudly"
        );

        let columns = project
            .with_db(|db| columns_of(db, "hostile_names"))
            .unwrap();
        assert_eq!(
            columns
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>(),
            vec!["order", "we\"ird", "from"],
            "PRAGMA reports the names verbatim"
        );

        let projection = columns
            .iter()
            .map(|(name, _)| value_expression(name))
            .collect::<Vec<_>>()
            .join(", ");
        let row: Vec<Option<String>> = project
            .with_db(|db| {
                db.query_row(
                    &format!("SELECT {projection} FROM {}", identifier("hostile_names")),
                    [],
                    |row| {
                        (0..3)
                            .map(|index| row.get::<_, Option<String>>(index))
                            .collect::<rusqlite::Result<Vec<_>>>()
                    },
                )
            })
            .unwrap();
        assert_eq!(
            row,
            vec![
                Some("text:'a'".to_string()),
                Some("text:'b'".to_string()),
                Some("integer:1".to_string()),
            ],
            "quoted keyword and quoted-quote columns must read back normally"
        );
    }

    /// Capture the panic message of a rejecting call, so a rejection test can
    /// assert *why* a name was refused instead of only that something panicked.
    fn rejection<T>(call: impl FnOnce() -> T + std::panic::UnwindSafe) -> String {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let outcome = std::panic::catch_unwind(call);
        std::panic::set_hook(previous);
        let payload = match outcome {
            Ok(_) => panic!("the call was expected to reject its argument"),
            Err(payload) => payload,
        };
        payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| payload.downcast_ref::<&str>().map(|text| text.to_string()))
            .unwrap_or_else(|| panic!("the rejection must carry a message"))
    }

    /// A-1 contract: ordinary-but-awkward names are accepted and reach SQL intact —
    /// reserved words, spaces, embedded quotes and non-ASCII text all become one
    /// quoted identifier, exercised through CREATE, a bound INSERT, a SELECT and
    /// `PRAGMA table_info`.
    #[test]
    fn accepted_identifier_shapes_reach_sql_intact() {
        let (_directory, project) = project();
        let names = [
            "order",
            "from",
            "group",
            "with space",
            "we\"ird",
            "π value",
            "资产",
            "SELECT",
        ];
        for (index, name) in names.iter().enumerate() {
            let table = identifier(name);
            let column = identifier(name);
            assert_eq!(table, quote_identifier(name), "both paths must render alike");
            assert_eq!(
                table[1..table.len() - 1].replace("\"\"", "\""),
                *name,
                "quoting must round-trip {name:?}"
            );

            project
                .with_db(|db| {
                    db.execute(
                        &format!("CREATE TABLE {table} ({column} TEXT)"),
                        [],
                    )?;
                    db.execute(
                        &format!("INSERT INTO {table} ({column}) VALUES (?1)"),
                        rusqlite::params![format!("value-{index}")],
                    )
                })
                .unwrap();

            let columns = project.with_db(|db| columns_of(db, name)).unwrap();
            assert_eq!(
                columns,
                vec![(name.to_string(), "TEXT".to_string())],
                "PRAGMA must report {name:?} verbatim"
            );
            let value: String = project
                .with_db(|db| {
                    db.query_row(
                        &format!("SELECT {column} FROM {table}"),
                        [],
                        |row| row.get(0),
                    )
                })
                .unwrap();
            assert_eq!(value, format!("value-{index}"), "{name:?} must read back");
        }
    }

    /// A-1 contract: the rejected shapes fail for their documented reason — empty,
    /// NUL, and control characters — never for some unrelated panic.
    #[test]
    fn rejected_identifiers_fail_with_their_reason() {
        let empty = rejection(|| identifier(""));
        assert!(empty.contains("empty schema identifier"), "{empty}");

        let nul = rejection(|| identifier("a\u{0}b"));
        assert!(nul.contains("NUL"), "{nul}");
        assert!(nul.contains("truncate"), "{nul}");

        for control in ['\t', '\n', '\r', '\u{1}', '\u{7f}', '\u{85}'] {
            let name = format!("a{control}b");
            let message = rejection(move || identifier(&name));
            assert!(
                message.contains("control character"),
                "{control:?} must be rejected as a control character, got {message}"
            );
        }

        // The rendering helper itself does not validate; only the entry point does.
        assert_eq!(quote_identifier("a\u{0}b"), "\"a\u{0}b\"");
    }

    /// A-1 contract: a name that looks like SQL injection stays inside the quotes,
    /// so the statement it produces is still a single identifier and cannot reach
    /// another table.
    #[test]
    fn a_quoting_attack_stays_inside_one_identifier() {
        let (_directory, project) = project();
        let hostile = "x\"; DROP TABLE pack_plans; --";
        project
            .with_db(|db| {
                db.execute(
                    &format!("CREATE TABLE {} (value TEXT)", identifier(hostile)),
                    [],
                )?;
                db.execute(
                    &format!("INSERT INTO {} (value) VALUES (?1)", identifier(hostile)),
                    rusqlite::params!["kept"],
                )
            })
            .unwrap();
        let value: String = project
            .with_db(|db| {
                db.query_row(
                    &format!("SELECT value FROM {}", identifier(hostile)),
                    [],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(value, "kept");
        let survivor: i64 = project
            .with_db(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE name='pack_plans'",
                    [],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(survivor, 1, "the quoted name must not escape into SQL syntax");
        let columns = project.with_db(|db| columns_of(db, hostile)).unwrap();
        assert_eq!(columns, vec![("value".to_string(), "TEXT".to_string())]);
    }

    /// C-1: the fingerprint is proved for TEXT and INTEGER only. A later migration
    /// that adds a REAL or BLOB column must fail the guard instead of silently
    /// assuming the representation stays injective for it.
    #[test]
    fn the_fingerprint_refuses_a_storage_class_it_is_not_proved_for() {
        let (_directory, project) = project();
        let pack = planned(&project, "pack-storage-guard");
        project
            .with_db(|db| db.execute("ALTER TABLE pack_members ADD COLUMN weight REAL", []))
            .unwrap();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            fingerprint(&project, &pack.pack_id)
        }));
        assert!(
            outcome.is_err(),
            "a REAL column must trip the storage-class guard instead of being fingerprinted blindly"
        );
    }

    /// Review B: the identity columns the per-column loop cannot mutate are proved
    /// here, each inside a savepoint SQLite rolls back. What each one proves is
    /// different, and none of it is "covered because it appears in the projection":
    ///
    /// - `pack_members.member_id` is projected, so renaming it changes a value in
    ///   place without moving the row.
    /// - `pack_members.pack_id` is the row selector, so moving the member to another
    ///   valid pack removes the row from this pack's fingerprint and adds it to the
    ///   other pack's.
    /// - `pack_plans.pack_id` is the selector too: a re-key would drop the plan row
    ///   from the `pack_id`-filtered fingerprint, and with members present the
    ///   foreign key rejects the re-key outright — which is why the loop above
    ///   skips it rather than corrupting the fixture.
    #[test]
    fn identity_columns_are_seen_by_the_fingerprint() {
        let (_directory, project) = project();
        let pack = planned(&project, "pack-identity");
        let other = planned(&project, "pack-identity-other");
        let member = member_id(&pack.pack_id);
        let baseline = fingerprint(&project, &pack.pack_id);
        let other_baseline = fingerprint(&project, &other.pack_id);
        assert_eq!(baseline.len(), 2, "plan row plus member row");
        assert_eq!(other_baseline.len(), 2);

        {
            let _savepoint = Savepoint::open(&project, "identity_member_id");
            let renamed = format!("{member}-renamed");
            let updated = project
                .with_db(|db| {
                    db.execute(
                        &format!(
                            "UPDATE {} SET {}=?1 WHERE {}=?2",
                            identifier("pack_members"),
                            identifier("member_id"),
                            identifier("member_id")
                        ),
                        rusqlite::params![renamed, member],
                    )
                })
                .unwrap();
            assert_eq!(updated, 1);
            let renamed_fingerprint = fingerprint(&project, &pack.pack_id);
            assert_eq!(
                renamed_fingerprint.len(),
                2,
                "a renamed member keeps the row, only its identity changes"
            );
            assert_ne!(
                renamed_fingerprint, baseline,
                "pack_members.member_id is projected directly"
            );
        }
        assert_eq!(
            fingerprint(&project, &pack.pack_id),
            baseline,
            "the savepoint restores the renamed member"
        );

        {
            let _savepoint = Savepoint::open(&project, "identity_member_pack_id");
            let moved = project
                .with_db(|db| {
                    db.execute(
                        &format!(
                            "UPDATE {} SET {}=?1 WHERE {}=?2",
                            identifier("pack_members"),
                            identifier("pack_id"),
                            identifier("member_id")
                        ),
                        rusqlite::params![other.pack_id, member],
                    )
                })
                .unwrap();
            assert_eq!(moved, 1, "the member moves to another *valid* pack");
            assert_eq!(
                fingerprint(&project, &pack.pack_id).len(),
                1,
                "the moved member leaves this pack's fingerprint"
            );
            let moved_other = fingerprint(&project, &other.pack_id);
            assert_eq!(
                moved_other.len(),
                3,
                "the moved member appears in the other pack's fingerprint"
            );
            assert_ne!(moved_other, other_baseline);
        }
        assert_eq!(fingerprint(&project, &pack.pack_id), baseline);
        assert_eq!(fingerprint(&project, &other.pack_id), other_baseline);

        {
            let _savepoint = Savepoint::open(&project, "identity_plan_pack_id");
            let rejected = project.with_db(|db| {
                db.execute(
                    &format!(
                        "UPDATE {} SET {}=?1 WHERE {}=?2",
                        identifier("pack_plans"),
                        identifier("pack_id"),
                        identifier("pack_id")
                    ),
                    rusqlite::params!["pack-identity-rekeyed", pack.pack_id],
                )
            });
            let error = rejected.expect_err(
                "the member foreign key must reject a plan re-key while members exist",
            );
            assert!(
                error.to_string().contains("FOREIGN KEY"),
                "unexpected rejection: {error}"
            );
            assert_eq!(
                fingerprint(&project, &pack.pack_id),
                baseline,
                "a rejected re-key changes nothing"
            );
        }
        assert_eq!(fingerprint(&project, &pack.pack_id), baseline);
    }

    /// Coverage proof: with the fingerprint projected from the live schema,
    /// changing any persisted column must change it — including the member
    /// `error_kind` / `error_detail` / `output_asset_id` / approval fields and
    /// the pack `approved_*` fields the earlier fingerprint missed. Each column
    /// is mutated and restored on its own, so a restore failure cannot hide a
    /// coverage gap. Every uncovered column is collected and reported together
    /// instead of stopping at the first one. Row identity columns (`pack_id`,
    /// `member_id`) key the row, so they are proved separately in
    /// `identity_columns_are_seen_by_the_fingerprint` rather than mutated here.
    #[test]
    fn the_fingerprint_covers_every_persisted_pack_column() {
        let (_directory, project) = project();
        let pack = planned(&project, "pack-fingerprint");
        let member = member_id(&pack.pack_id);
        let baseline = fingerprint(&project, &pack.pack_id);
        assert_eq!(
            baseline.len(),
            2,
            "one pack_plans row and one pack_members row"
        );
        assert_eq!(baseline[0][0].as_deref(), Some("pack_plans"));
        assert_eq!(baseline[1][0].as_deref(), Some("pack_members"));

        let mut mutated = 0usize;
        let mut uncovered: Vec<String> = Vec::new();
        for (table, key_column, key) in [
            ("pack_plans", "pack_id", pack.pack_id.as_str()),
            ("pack_members", "member_id", member.as_str()),
        ] {
            let columns = project.with_db(|db| columns_of(db, table)).unwrap();
            assert!(
                columns.iter().any(|(column, _)| column == key_column),
                "{table} must expose its identity column"
            );
            for (column, declared_type) in columns {
                if column == key_column || (table == "pack_members" && column == "pack_id") {
                    continue;
                }
                assert!(
                    matches!(declared_type.as_str(), "TEXT" | "INTEGER"),
                    "{table}.{column} has declared type {declared_type:?}, which this proof does not cover"
                );
                let original: Option<String> = project
                    .with_db(|db| {
                        db.query_row(
                            &format!(
                                "SELECT CAST({} AS TEXT) FROM {} WHERE {}=?1",
                                identifier(&column),
                                identifier(table),
                                identifier(key_column),
                            ),
                            rusqlite::params![key],
                            |row| row.get(0),
                        )
                    })
                    .unwrap();
                let replacement = match &original {
                    Some(text) => format!("{text}-fingerprint-mutation"),
                    None => "fingerprint-mutation".to_string(),
                };
                let updated = project
                    .with_db(|db| {
                        db.execute(
                            &format!(
                                "UPDATE {} SET {}=?1 WHERE {}=?2",
                                identifier(table),
                                identifier(&column),
                                identifier(key_column)
                            ),
                            rusqlite::params![replacement, key],
                        )
                    })
                    .unwrap();
                assert_eq!(
                    updated, 1,
                    "{table}.{column} must be writable for this coverage proof"
                );

                if fingerprint(&project, &pack.pack_id) == baseline {
                    uncovered.push(format!("{table}.{column}"));
                }

                match &original {
                    Some(text) => project
                        .with_db(|db| {
                            db.execute(
                                &format!(
                                    "UPDATE {} SET {}=?1 WHERE {}=?2",
                                    identifier(table),
                                    identifier(&column),
                                    identifier(key_column)
                                ),
                                rusqlite::params![text, key],
                            )
                        })
                        .unwrap(),
                    None => project
                        .with_db(|db| {
                            db.execute(
                                &format!(
                                    "UPDATE {} SET {}=NULL WHERE {}=?1",
                                    identifier(table),
                                    identifier(&column),
                                    identifier(key_column)
                                ),
                                rusqlite::params![key],
                            )
                        })
                        .unwrap(),
                };
                assert_eq!(
                    fingerprint(&project, &pack.pack_id),
                    baseline,
                    "{table}.{column} must restore exactly, so coverage is independent per column"
                );
                mutated += 1;
            }
        }
        assert!(
            uncovered.is_empty(),
            "the fingerprint misses persisted columns: {uncovered:?}"
        );
        assert!(
            mutated >= 30,
            "the proof must have walked the whole schema, not a handful of columns (saw {mutated})"
        );
    }

    /// Simulate a takeover's effect: a newer ownership generation publishes a
    /// strictly newer epoch. The real takeover advances it through the same
    /// statement when the new session opens the project.
    fn bump_fence(project: &ProjectState) {
        project
            .with_db(|db| db.execute("UPDATE project_fence SET epoch = epoch + 1 WHERE id = 1", []))
            .unwrap();
    }

    #[test]
    fn ownership_publishes_an_epoch_and_each_reopen_advances_it() {
        let (directory, project) = project();
        assert_eq!(project.fence_epoch(), 1, "the first owner starts at epoch 1");
        assert!(project.lock_ownership().is_some());
        project.release_lock().unwrap();
        drop(project);

        let reopened = ProjectState::open(&directory.path().join("AdvancePackRecovery")).unwrap();
        assert_eq!(
            reopened.fence_epoch(),
            2,
            "a later ownership generation is strictly newer"
        );
    }

    #[test]
    fn a_stale_epoch_cannot_claim_a_member() {
        let (_directory, project) = project();
        let pack = planned(&project, "pack-epoch-claim");
        let member = member_id(&pack.pack_id);
        bump_fence(&project);

        let refusal = claim_member_for_dispatch(
            &project,
            &pack.pack_id,
            &member,
            None,
            pack.revision,
        )
        .expect_err("a superseded epoch must not claim");
        assert!(
            refusal.0.contains("ownership was taken over"),
            "unexpected refusal: {}",
            refusal.0
        );
        let reloaded = load_pack(&project, &pack.pack_id).unwrap().unwrap();
        assert_eq!(
            reloaded.members[0].member_state,
            MemberState::Planned,
            "the stale claim wrote nothing"
        );
        assert!(reloaded.members[0].job_id.is_none());
    }

    #[test]
    fn a_stale_epoch_cannot_persist_a_member_failure() {
        let (_directory, project) = project();
        let pack = planned(&project, "pack-epoch-fail");
        let member = member_id(&pack.pack_id);
        bump_fence(&project);

        let refusal = ineligible_member(&project, &pack.pack_id, &member, "budget-exhausted")
            .expect_err("a superseded epoch must not fail a member");
        assert!(
            refusal.0.contains("ownership was taken over"),
            "unexpected refusal: {}",
            refusal.0
        );
        let reloaded = load_pack(&project, &pack.pack_id).unwrap().unwrap();
        assert_eq!(reloaded.members[0].member_state, MemberState::Planned);
        assert!(reloaded.members[0].error_kind.is_none());
    }

    #[test]
    fn a_missing_fence_row_fails_closed() {
        let (_directory, project) = project();
        let pack = planned(&project, "pack-epoch-missing");
        let member = member_id(&pack.pack_id);
        project
            .with_db(|db| db.execute("DELETE FROM project_fence WHERE id = 1", []))
            .unwrap();

        let refusal = claim_member_for_dispatch(
            &project,
            &pack.pack_id,
            &member,
            None,
            pack.revision,
        )
        .expect_err("a missing fence row must refuse, not authorize");
        assert!(
            refusal.0.contains("ownership was taken over"),
            "unexpected refusal: {}",
            refusal.0
        );
    }

    #[test]
    fn a_current_epoch_still_claims_and_fails_members() {
        let (_directory, project) = project();
        let pack = planned(&project, "pack-epoch-current");
        let member = member_id(&pack.pack_id);
        let claim = claim_member_for_dispatch(
            &project,
            &pack.pack_id,
            &member,
            None,
            pack.revision,
        )
        .unwrap();
        assert!(matches!(claim, MemberClaim::Won { .. }));

        let other = planned(&project, "pack-epoch-current-b");
        let other_member = member_id(&other.pack_id);
        let failed = ineligible_member(&project, &other.pack_id, &other_member, "budget-exhausted")
            .unwrap();
        assert!(matches!(failed, MemberDispatch::Failed { .. }));
    }

    /// Two members, the second required-dependent on the first, so the
    /// dependency/cascade paths have something to write.
    fn chained_spec(pack_id: &str) -> PackSpec {
        let first = format!("{pack_id}-a");
        PackSpec {
            pack_id: pack_id.into(),
            goal: format!("chained pack {pack_id}"),
            style: StyleSpec::default(),
            reference_ids: vec![],
            pack_approval_required: false,
            members: vec![
                MemberSpec {
                    member_id: first.clone(),
                    capability: "image".into(),
                    prompt: "upstream asset".into(),
                    required: true,
                    depends_on: vec![],
                    optional_depends_on: vec![],
                    style_override: BTreeMap::new(),
                    approval_required: false,
                    max_attempts: None,
                },
                MemberSpec {
                    member_id: format!("{pack_id}-b"),
                    capability: "image".into(),
                    prompt: "downstream asset".into(),
                    required: true,
                    depends_on: vec![first],
                    optional_depends_on: vec![],
                    style_override: BTreeMap::new(),
                    approval_required: false,
                    max_attempts: None,
                },
            ],
        }
    }

    #[test]
    fn every_public_mutator_refuses_a_superseded_epoch() {
        let (_directory, project) = project();
        let pack = plan_pack(&project, &chained_spec("pack-stale-all")).unwrap();
        let upstream = "pack-stale-all-a".to_string();
        bump_fence(&project);

        let refusals: Vec<(&str, Result<(), PackError>)> = vec![
            (
                "plan_pack",
                plan_pack(&project, &chained_spec("pack-stale-new")).map(|_| ()),
            ),
            (
                "approve_pack",
                approve_pack(&project, &pack.pack_id, "ops").map(|_| ()),
            ),
            (
                "approve_member",
                approve_member(&project, &pack.pack_id, &upstream, "ops").map(|_| ()),
            ),
            (
                "invalidate_downstream",
                invalidate_downstream(&project, &pack.pack_id, &upstream, true).map(|_| ()),
            ),
            ("cancel_pack", cancel_pack(&project, &pack.pack_id).map(|_| ())),
            (
                "cancel_member",
                cancel_member(&project, &pack.pack_id, &upstream).map(|_| ()),
            ),
        ];
        for (label, result) in refusals {
            let error = result.expect_err(label);
            assert!(
                error.0.contains("ownership was taken over"),
                "{label}: unexpected refusal: {}",
                error.0
            );
        }

        let unchanged = load_pack(&project, &pack.pack_id).unwrap().unwrap();
        assert_eq!(unchanged.revision, pack.revision);
        assert_eq!(unchanged.state, pack.state, "no refused write moved the pack");
        assert_eq!(unchanged.members.len(), 2);
        assert!(unchanged.approved_by.is_none());
        assert!(unchanged.members.iter().all(|m| !m.member_state.is_terminal()));
    }

    #[test]
    fn repeated_stale_refusals_do_not_corrupt_or_deadlock() {
        let (_directory, project) = project();
        let pack = plan_pack(&project, &spec("pack-stale-repeat")).unwrap();
        let member = member_id(&pack.pack_id);
        bump_fence(&project);

        for _ in 0..3 {
            assert!(cancel_pack(&project, &pack.pack_id).is_err());
            assert!(approve_pack(&project, &pack.pack_id, "ops").is_err());
            assert!(plan_pack(&project, &spec("pack-stale-repeat-2")).is_err());
            assert!(
                claim_member_for_dispatch(&project, &pack.pack_id, &member, None, pack.revision)
                    .is_err()
            );
        }

        let reloaded = load_pack(&project, &pack.pack_id).unwrap().unwrap();
        assert_eq!(reloaded.state, pack.state);
        assert!(
            reloaded
                .members
                .iter()
                .all(|m| m.member_state == MemberState::Planned && m.job_id.is_none()),
            "repeated refusals left every member untouched"
        );
    }

    /// The pack-owned insert boundary: a queued row is created only while the
    /// project's fence row still names this session's epoch, and the comparison
    /// runs inside the same transaction as the insert.
    #[test]
    fn a_superseded_epoch_cannot_queue_a_job() {
        let (_directory, project) = project();
        let job = uuid::Uuid::now_v7();
        let epoch = project.fence_epoch();
        bump_fence(&project);

        let error = crate::jobs::insert_job_with_id_at_epoch(
            &project,
            &job,
            "diagnostic.delay",
            "{}".into(),
            1,
            epoch,
        )
        .expect_err("a superseded epoch must not queue a job");
        assert!(
            matches!(error, crate::jobs::JobError::StaleProjectOwner),
            "unexpected refusal: {error}"
        );
        assert_eq!(job_count(&project), 0, "a refused insert leaves no job row");
    }

    #[test]
    fn the_current_epoch_can_still_queue_a_job() {
        let (_directory, project) = project();
        let job = uuid::Uuid::now_v7();
        crate::jobs::insert_job_with_id_at_epoch(
            &project,
            &job,
            "diagnostic.delay",
            "{}".into(),
            1,
            project.fence_epoch(),
        )
        .expect("the live epoch permits the insert");
        assert_eq!(job_count(&project), 1);
    }

    #[test]
    fn a_missing_fence_row_refuses_the_job_insert() {
        let (_directory, project) = project();
        let job = uuid::Uuid::now_v7();
        let epoch = project.fence_epoch();
        project
            .with_db(|db| db.execute("DELETE FROM project_fence WHERE id = 1", []))
            .unwrap();

        let error = crate::jobs::insert_job_with_id_at_epoch(
            &project,
            &job,
            "diagnostic.delay",
            "{}".into(),
            1,
            epoch,
        )
        .expect_err("a missing fence row must fail closed");
        assert!(
            matches!(error, crate::jobs::JobError::StaleProjectOwner),
            "unexpected refusal: {error}"
        );
        assert_eq!(job_count(&project), 0);
    }

    #[test]
    fn repeated_stale_job_refusals_leave_no_rows_behind() {
        let (_directory, project) = project();
        let epoch = project.fence_epoch();
        bump_fence(&project);
        for _ in 0..3 {
            let job = uuid::Uuid::now_v7();
            assert!(
                crate::jobs::insert_job_with_id_at_epoch(
                    &project,
                    &job,
                    "diagnostic.delay",
                    "{}".into(),
                    1,
                    epoch,
                )
                .is_err()
            );
        }
        assert_eq!(job_count(&project), 0);
        // The database is still usable after repeated refusals.
        crate::jobs::insert_job_with_id(
            &project,
            &uuid::Uuid::now_v7(),
            "diagnostic.delay",
            "{}".into(),
            1,
        )
        .expect("an unguarded insert still works");
        assert_eq!(job_count(&project), 1);
    }

    /// The pack path itself: `create_member_job` must not queue anything once
    /// the session's epoch is superseded, so no member can be reported
    /// `Dispatched` on the strength of a refused insert.
    #[test]
    fn a_superseded_epoch_cannot_create_a_member_job() {
        let (_directory, project) = project();
        let pack = planned(&project, "pack-job-create");
        let member = member_id(&pack.pack_id);
        let job_id = pack_attempt_job_id(&pack.pack_id, &member, 1);
        let input = BuiltPackInput {
            capability: TaskCapability::Image,
            provider_id: "local.a1111".into(),
            prompt: "a game asset for the pack".into(),
            checkpoint: None,
            source_asset_id: None,
            mode_is_image_to_3d: false,
        };
        let parts = parts();
        bump_fence(&project);

        let error = create_member_job(&project, &input, &job_id, &ctx(&parts))
            .expect_err("a superseded epoch must not create the member job");
        assert!(
            error.0.contains("before the job could be queued"),
            "the refusal must be the stale-owner one, not a provider gate: {}",
            error.0
        );
        assert_eq!(job_count(&project), 0, "no queued row was left behind");
        let reloaded = load_pack(&project, &pack.pack_id).unwrap().unwrap();
        assert!(reloaded.members[0].job_id.is_none());
    }

    /// A real takeover, through the production lock claim: a stranded (provably
    /// dead) lock record is taken over by `ProjectState::open`, which publishes a
    /// strictly newer epoch. The superseded session keeps working on the same
    /// database and is refused by every fenced write.
    #[test]
    fn a_real_takeover_publishes_a_newer_epoch_and_the_old_session_is_refused() {
        let (directory, a) = project();
        let root = directory.path().join("AdvancePackRecovery");
        let epoch_a = a.fence_epoch();
        assert_eq!(epoch_a, 1, "the first owner publishes epoch 1");
        assert_eq!(persisted_epoch(&a), epoch_a);
        let pack = planned(&a, "pack-takeover");
        let member = member_id(&pack.pack_id);
        let refused_job = uuid::Uuid::now_v7();

        strand_lock_with_a_dead_owner(&a);
        let b = ProjectState::open(&root)
            .expect("the production open path takes over a provably dead owner's lock");
        let epoch_b = b.fence_epoch();
        assert!(
            epoch_b > epoch_a,
            "takeover must publish a strictly newer epoch ({epoch_b} vs {epoch_a})"
        );
        assert_eq!(
            persisted_epoch(&b),
            epoch_b,
            "the published epoch is the persisted one"
        );

        // A still holds its old cached epoch and has lost the ownership proof.
        assert_eq!(a.fence_epoch(), epoch_a, "the old session keeps its own epoch");
        assert!(
            a.lock_ownership().is_none(),
            "the displaced session can no longer prove ownership"
        );

        // Every fenced pack write refuses, through the public entry points.
        assert!(plan_pack(&a, &spec("pack-takeover-new")).is_err());
        assert!(
            claim_member_for_dispatch(&a, &pack.pack_id, &member, None, pack.revision).is_err()
        );
        assert!(cancel_pack(&a, &pack.pack_id).is_err());

        // The guarded job insert refuses A's epoch and queues nothing.
        let refusal = crate::jobs::insert_job_with_id_at_epoch(
            &a,
            &refused_job,
            "diagnostic.delay",
            "{}".into(),
            1,
            epoch_a,
        )
        .expect_err("the superseded session cannot queue a job");
        assert!(
            matches!(refusal, crate::jobs::JobError::StaleProjectOwner),
            "unexpected refusal: {refusal}"
        );
        let queued: i64 = a
            .with_db(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM jobs WHERE job_id=?1",
                    rusqlite::params![refused_job.to_string()],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(queued, 0, "no queued row was left behind");

        // The new generation mutates and queues through the same paths.
        let pack_b = plan_pack(&b, &spec("pack-takeover-b")).expect("the new owner mutates");
        let job_b = uuid::Uuid::now_v7();
        crate::jobs::insert_job_with_id_at_epoch(
            &b,
            &job_b,
            "diagnostic.delay",
            "{}".into(),
            1,
            epoch_b,
        )
        .expect("the new owner queues under its own epoch");
        assert_eq!(job_count(&b), 1, "exactly the new owner's job exists");
        assert!(
            load_pack(&a, &pack_b.pack_id).unwrap().is_some(),
            "both sessions share the database; only the fenced writes differ"
        );
    }

    #[test]
    fn a_refused_open_publishes_nothing_and_repeated_takeovers_stay_consistent() {
        let (directory, a) = project();
        let root = directory.path().join("AdvancePackRecovery");
        let epoch_a = a.fence_epoch();

        // A live owner is never displaced: the second open is refused and publishes
        // nothing, and the owner keeps its proof.
        let refused = ProjectState::open(&root);
        assert!(refused.is_err(), "a live owner's lock is not taken over");
        assert_eq!(persisted_epoch(&a), epoch_a, "a refused open publishes nothing");
        assert_eq!(a.fence_epoch(), epoch_a);
        assert!(a.owns_project_lock(), "the live owner keeps its lock");

        // Repeated real takeovers: each publishes a strictly newer epoch and retires
        // the previous session without deadlocking or corrupting the fence.
        let mut retired: Vec<ProjectState> = Vec::new();
        let mut current = a;
        let mut last = epoch_a;
        for cycle in 0..2 {
            strand_lock_with_a_dead_owner(&current);
            let next = ProjectState::open(&root)
                .unwrap_or_else(|error| panic!("cycle {cycle}: takeover failed: {error}"));
            let epoch = next.fence_epoch();
            assert!(epoch > last, "cycle {cycle}: {epoch} must exceed {last}");
            assert_eq!(persisted_epoch(&next), epoch);
            last = epoch;

            assert!(
                plan_pack(&current, &spec(&format!("pack-cycle-{cycle}"))).is_err(),
                "cycle {cycle}: the retired session cannot plan"
            );
            assert!(
                crate::jobs::insert_job_with_id_at_epoch(
                    &current,
                    &uuid::Uuid::now_v7(),
                    "diagnostic.delay",
                    "{}".into(),
                    1,
                    current.fence_epoch(),
                )
                .is_err(),
                "cycle {cycle}: the retired session cannot queue"
            );
            assert_eq!(job_count(&next), 0, "cycle {cycle}: nothing was queued");

            retired.push(current);
            current = next;
        }
        assert!(
            current.lock_ownership().is_some(),
            "the final generation still owns the project"
        );
        assert_eq!(persisted_epoch(&current), last);
    }

    #[test]
    fn a_current_epoch_still_approves_and_cancels() {
        let (_directory, project) = project();
        let pack = plan_pack(&project, &spec("pack-current-ok")).unwrap();

        let approved = approve_pack(&project, &pack.pack_id, "ops").unwrap();
        assert_eq!(approved.approved_by.as_deref(), Some("ops"));

        let (cancelled, live) = cancel_pack(&project, &pack.pack_id).unwrap();
        assert_eq!(cancelled.state, PackState::Cancelled);
        assert!(live.is_empty(), "no job was dispatched by this test");
        let member = &cancelled.members[0];
        assert_eq!(member.member_state, MemberState::Cancelled);
    }

    #[test]
    fn a_stale_revision_refuses_even_with_a_current_epoch() {
        let (_directory, project) = project();
        let pack = planned(&project, "pack-epoch-revision");
        let member = member_id(&pack.pack_id);
        let claim = claim_member_for_dispatch(
            &project,
            &pack.pack_id,
            &member,
            None,
            pack.revision + 1,
        )
        .unwrap();
        assert_eq!(
            claim,
            MemberClaim::Ineligible {
                state: "revised-concurrently".into()
            }
        );
    }
}
