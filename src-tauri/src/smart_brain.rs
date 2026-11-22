//! Dashboard-facing routing for a natural-language goal.
//!
//! This module adds no intelligence of its own: it classifies a goal with a
//! deterministic keyword rule, then asks the existing planner for the real
//! ordered candidates and their evidence. Nothing here invents a model, a
//! provider, an availability fact or a capability — if the planner returns no
//! candidate, the decision says so and execution is reported as unsupported.

use serde::Serialize;

use crate::model_strategy::{self, Choice, Offers, Source, TaskKind};

/// The routing decision the Dashboard displays before anything runs.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutingDecision {
    pub goal: String,
    pub task_kind: String,
    pub candidates: Vec<Choice>,
    pub selected: Option<Choice>,
    pub provider_id: Option<String>,
    pub model: Option<String>,
    /// Capability evidence: where each fact came from. The planner's own reasons
    /// are the only evidence used, so this is never more confident than it is.
    pub evidence: Vec<String>,
    pub routing_reason: String,
    pub requires_confirmation: bool,
    /// Whether `start_task` can run this kind today, and why not when it can't.
    pub executable: bool,
    /// A candidate this card can actually start, when one exists but is not the
    /// selected one — the Dashboard shows it so the override is discoverable.
    pub executable_provider: Option<String>,
    /// The real path Run takes for this task, in the words the Dashboard shows.
    pub execution_path: Option<String>,
    /// True when the listed selected model is a recommendation only and the real
    /// execution routing decides the model (Coding runs the configured chain).
    pub selection_is_advisory: bool,
    /// The routing strategy execution will actually follow, in the app's words.
    pub execution_route: Option<String>,
    pub unsupported_reason: Option<String>,
    pub override_applied: bool,
    /// The persisted plan this preview belongs to, when the backend could
    /// create or reuse one. The Dashboard reads that plan instead of inventing
    /// its own task list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_id: Option<String>,
}

/// Deterministic goal → task family, matched on whole words.
///
/// Whole-word matching is the point: `contains("art")` classified "restart the
/// build" as an image request. Plural forms are folded so "images" matches
/// "image", and nothing else is inferred from a token's spelling.
pub fn classify(goal: &str) -> TaskKind {
    let words: Vec<String> = goal
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| {
            let lowered = word.to_ascii_lowercase();
            // Fold simple plurals only ("images" → "image"); "imageable" keeps
            // its own shape and therefore never matches the image token.
            if lowered.len() > 4 && lowered.ends_with('s') {
                lowered[..lowered.len() - 1].to_string()
            } else {
                lowered
            }
        })
        .collect();
    let has = |needles: &[&str]| words.iter().any(|word| needles.contains(&word.as_str()));

    // Software intent wins over a medium word: "fix the image cache" is work on
    // code, not a request to generate an image. These are engineering actions
    // and artefacts — no medium noun alone can outrank them.
    const CODE_INTENT: &[&str] = &[
        "fix",
        "fixes",
        "fixed",
        "debug",
        "debugging",
        "refactor",
        "refactoring",
        "implement",
        "patch",
        "bug",
        "bugfix",
        "crash",
        "crashing",
        "compile",
        "compiler",
        "lint",
        "typo",
        "regression",
        "api",
        "endpoint",
        "function",
        "method",
        "class",
        "module",
        "component",
        "handler",
        "middleware",
        "script",
        "sdk",
        "dependency",
        "repository",
        "commit",
        "schema",
        "query",
        "database",
        "sql",
        "parser",
        "parsing",
        "loader",
        "importer",
        "pipeline",
        "cache",
        "playback",
        "streaming",
        "runtime",
        "codebase",
        "stacktrace",
        "unit",
    ];
    if has(CODE_INTENT) {
        return TaskKind::Coding;
    }

    // Precedence: the more specific medium wins ("render a video" is video).
    if has(&["3d", "glb", "mesh", "hunyuan3d"]) {
        return TaskKind::Model3d;
    }
    if has(&["video", "clip", "animation", "footage"]) {
        return TaskKind::Video;
    }
    if has(&[
        "image",
        "picture",
        "art",
        "illustration",
        "render",
        "texture",
    ]) {
        return TaskKind::Image;
    }
    TaskKind::Coding
}

pub(crate) fn kind_name(task: TaskKind) -> String {
    format!("{task:?}").to_ascii_lowercase()
}

/// Whether `start_task` has a real job path for this provider in this family.
///
/// Image is the one family with two launchable providers today: the local engine
/// and the cloud Gemini adapter. A candidate only reaches the plan once its own
/// evidence exists (an enabled engine, or a key plus cloud consent), so this
/// check names the execution paths without inventing another availability gate.
fn is_launchable(task: TaskKind, provider_id: &str) -> bool {
    match task {
        TaskKind::Image => {
            provider_id == crate::image_generation::PROVIDER_ID
                || provider_id == crate::image_generation::CLOUD_PROVIDER_ID
        }
        TaskKind::Video => provider_id == crate::video_generation::PROVIDER_ID,
        TaskKind::Model3d => provider_id == crate::hunyuan_generation::HUNYUAN_PROVIDER_ID,
        TaskKind::Coding => false,
    }
}

/// Build the decision from the real planner plus an optional validated override.
pub fn decide(
    goal: &str,
    offers: &Offers,
    provider_override: Option<&str>,
    model_override: Option<&str>,
) -> RoutingDecision {
    let task = classify(goal);
    let candidates = model_strategy::plan(task, offers);
    let mut override_applied = false;
    let mut override_error = None;

    let selected = match provider_override {
        Some(provider) => match candidates
            .iter()
            .find(|choice| choice.provider_id == provider)
        {
            Some(choice) => {
                override_applied = true;
                Some(choice.clone())
            }
            None => {
                override_error = Some(format!(
                    "{provider} has no available candidate for this task right now"
                ));
                // The override is refused, not silently replaced: the user must
                // see that their choice was not available.
                None
            }
        },
        None => candidates.first().cloned(),
    };

    // A model override must name a model the chosen provider really offers. It
    // is resolved against that provider's candidates, so a decision made before
    // a catalog change still starts the model the user saw instead of being
    // refused for a candidate that merely moved down the list.
    let mut selected = selected;
    if let (Some(model), Some(choice)) = (model_override, selected.as_ref())
        && choice.model != model
    {
        match candidates.iter().find(|candidate| {
            candidate.provider_id == choice.provider_id && candidate.model == model
        }) {
            Some(matching) => {
                selected = Some(matching.clone());
                override_applied = true;
            }
            None => {
                // For Coding the pick is advisory: the agent runs its configured
                // chain, so an absent model name must not block the task.
                if !matches!(task, TaskKind::Coding) {
                    override_error = Some(format!(
                        "{model} is not an available model for {}",
                        choice.provider_id
                    ));
                }
            }
        }
    }
    // The first candidate this card can actually start, named by the real
    // provider id the job engine validates against.
    let runnable_provider = candidates
        .iter()
        .find(|candidate| is_launchable(task, &candidate.provider_id))
        .map(|candidate| candidate.provider_id.clone());
    // Coding runs through the existing code agent, which uses the configured
    // LLM chain (Smart Auto picks the route per turn). It is executable when a
    // real model route exists at all: a reachable local runtime or a cloud key.
    let coding_route_ready = matches!(task, TaskKind::Coding)
        && (offers.local_llm || (offers.online && !offers.cloud_coding.is_empty()));
    let base_executable = if matches!(task, TaskKind::Coding) {
        coding_route_ready
    } else {
        selected
            .as_ref()
            .is_some_and(|choice| is_launchable(task, &choice.provider_id))
    };
    let execution_path = match task {
        TaskKind::Coding => coding_route_ready.then(|| {
            "code agent — reads project files, proposes edits, runs approved commands".to_string()
        }),
        TaskKind::Image if base_executable => {
            let cloud = selected.as_ref().is_some_and(|choice| {
                choice.provider_id == crate::image_generation::CLOUD_PROVIDER_ID
            });
            Some(if cloud {
                "image job — cloud Gemini (Nano Banana), billed per image".to_string()
            } else {
                "image job — local generation engine".to_string()
            })
        }
        TaskKind::Video if base_executable => {
            Some("video job — local ComfyUI/Wan engine, started on demand when idle".to_string())
        }
        TaskKind::Model3d if base_executable => Some(
            "3D job — local Hunyuan3D, then Blender cleanup and approval in 3D Studio".to_string(),
        ),
        _ => None,
    };

    // A refused override makes the task non-executable even when the default
    // candidate would have been runnable: the user's choice was not available.
    let executable = base_executable && override_error.is_none();
    let unsupported_reason = override_error.clone().or_else(|| {
        if executable {
            None
        } else if selected.is_none() {
            Some(match task {
                TaskKind::Coding => {
                    "no coding model is available right now — connect a cloud key or start a local runtime".into()
                }
                // Name the engine the user has to set up instead of a generic
                // "nothing available": each family has exactly one local path.
                TaskKind::Video => {
                    "no video engine is available — enable the local ComfyUI engine in the Video Generator".into()
                }
                TaskKind::Model3d => {
                    "no 3D engine is available — install Hunyuan3D or point NEXORA at its folder in Settings".into()
                }
                TaskKind::Image => "no available provider satisfies this task right now".into(),
            })
        } else {
            Some(match (task, runnable_provider.as_deref(), selected.as_ref()) {
                (_, Some(runnable), Some(choice)) => format!(
                    "{} cannot be started from this card; set the provider override to {runnable}",
                    choice.provider_id
                ),
                (TaskKind::Image, _, _) => {
                    "only the local image engine can be started from here; enable it in the image provider settings".into()
                }
                _ => "this task family has no executable path wired to the Dashboard yet".into(),
            })
        }
    });

    RoutingDecision {
        goal: goal.trim().to_string(),
        task_kind: kind_name(task),
        evidence: candidates
            .iter()
            .map(|choice| {
                format!(
                    "{} / {} — {}",
                    choice.provider_id, choice.model, choice.reason
                )
            })
            .collect(),
        routing_reason: match selected.as_ref() {
            Some(choice) => {
                let source = match choice.source {
                    Source::Online => "online",
                    Source::Local => "local",
                };
                format!(
                    "{} chosen for {} — {} ({} of {} candidate(s))",
                    choice.model,
                    kind_name(task),
                    choice.reason,
                    source,
                    candidates.len()
                )
            }
            None => "no candidate: nothing is available for this task right now".to_string(),
        },
        candidates,
        selected,
        provider_id: None,
        model: None,
        requires_confirmation: false,
        executable,
        executable_provider: runnable_provider,
        execution_path,
        selection_is_advisory: false,
        execution_route: None,
        unsupported_reason,
        override_applied,
        plan_id: None,
    }
    .with_selection()
}

impl RoutingDecision {
    fn with_selection(mut self) -> Self {
        if let Some(choice) = self.selected.clone() {
            self.provider_id = Some(choice.provider_id);
            self.model = Some(choice.model);
        }
        self
    }
}

/// What `start_task` actually did.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartedTask {
    /// Job id for image tasks, code-agent run id for coding tasks.
    pub job_id: String,
    pub status: String,
    pub task_kind: String,
    pub provider_id: String,
    pub model: String,
    pub goal: String,
    /// The agent's own summary of what it did, when it produced one.
    pub summary: Option<String>,
    pub files_written: Vec<String>,
    pub steps_used: Option<u32>,
    pub error_message: Option<String>,
    /// The persisted execution plan this start belongs to. Present when the
    /// entry point created or reused a plan, so the Dashboard reads the same
    /// record the backend will advance.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_id: Option<String>,
}

impl RoutingDecision {
    /// Attach what execution will really do. For Coding the planner's pick is a
    /// recommendation: the code agent runs the configured LLM chain (or Smart
    /// Auto), so the preview must say so instead of promising one model.
    pub fn with_execution_route(mut self, route: Option<String>) -> Self {
        if self.task_kind == "coding" {
            self.selection_is_advisory = true;
            if let Some(route) = route {
                self.routing_reason = format!(
                    "{} — recommended only; execution uses: {route}",
                    self.routing_reason
                );
                self.execution_route = Some(route);
            }
        }
        self
    }
}

/// Bind a Smart Brain decision through canonical selection admission.
///
/// The planner's ordered candidates stay visible as planning context, but only
/// an independently verified candidate remains in `selected`: the first gated
/// choice that binds keeps its place, and every unadmitted candidate is
/// removed from selection (not replaced by an unverified fallback). When the
/// caller passed an explicit provider/model override, `allow_fallback` is
/// false and only that choice is tested, so a refused override can never
/// drift to another provider. The returned binding is the execution
/// authority the plan must persist.
///
/// Chat/coding and the planning-family capabilities have no provider
/// execution probe — they authenticate with keys/endpoints, not sealed
/// evidence — so canonical gating would refuse every choice and disable
/// them. The planner's choice stands for these, exactly as before
/// selection admission existed; only the job engine's media capabilities
/// (image, video, 3D, mesh, material) go through the gate.
pub fn bind_canonical_model_selection(
    decision: &mut RoutingDecision,
    capability: crate::orchestrator::TaskCapability,
    image_config: &crate::image_generation::ImageProviderConfig,
    checkpoint: Option<&str>,
    allow_fallback: bool,
) -> crate::orchestrator::RouteBinding {
    if matches!(
        capability,
        crate::orchestrator::TaskCapability::Code
            | crate::orchestrator::TaskCapability::Planning
            | crate::orchestrator::TaskCapability::Quality
            | crate::orchestrator::TaskCapability::Delivery
    ) {
        if let Some(choice) = decision.selected.clone() {
            decision.provider_id = Some(choice.provider_id.clone());
            decision.model = Some(choice.model.clone());
            decision.executable = true;
            decision.executable_provider = Some(choice.provider_id.clone());
            decision.unsupported_reason = None;
            return crate::orchestrator::RouteBinding {
                capability,
                provider_id: Some(choice.provider_id.clone()),
                model: Some(choice.model.clone()),
                basis: crate::orchestrator::BindingBasis::ModelPlan,
                reason: choice.reason.clone(),
                alternatives: Vec::new(),
                decision_authority: crate::orchestrator::DECISION_AUTHORITY.into(),
                readiness: None,
            };
        }
    }
    let mut ordered = Vec::new();
    if let Some(selected) = decision.selected.clone() {
        ordered.push(selected);
    }
    if allow_fallback {
        for candidate in &decision.candidates {
            if !ordered.iter().any(|choice: &Choice| {
                choice.provider_id == candidate.provider_id && choice.model == candidate.model
            }) {
                ordered.push(candidate.clone());
            }
        }
    }

    let mut refusal: Option<crate::orchestrator::RouteBinding> = None;
    for choice in ordered {
        let gate = crate::orchestrator::model_selection_gate(
            capability,
            Some(&choice),
            image_config,
            checkpoint,
        );
        let binding = crate::orchestrator::bind(capability, None, Some(&choice), gate);
        if binding.provider_id.is_some() {
            decision.selected = Some(choice.clone());
            decision.provider_id = binding.provider_id.clone();
            decision.model = binding.model.clone();
            decision.executable = true;
            decision.executable_provider = binding.provider_id.clone();
            decision.unsupported_reason = None;
            return binding;
        }
        refusal = Some(binding);
    }

    let binding = refusal.unwrap_or_else(|| {
        let gate =
            crate::orchestrator::model_selection_gate(capability, None, image_config, checkpoint);
        crate::orchestrator::bind(capability, None, None, gate)
    });
    decision.selected = None;
    decision.provider_id = None;
    decision.model = None;
    decision.executable = false;
    decision.executable_provider = None;
    decision.unsupported_reason = Some(binding.reason.clone());
    binding
}

/// The Dashboard coding dispatch guard, shared with the code-agent entry point
/// so the command and the agent cannot disagree about what is acceptable.
///
/// `expected` is the project the caller planned against; `active_duplicates`
/// counts identically-tasked runs already in progress.
pub fn coding_dispatch_target(
    open_project: Option<&str>,
    expected: Option<&str>,
    active_duplicates: i64,
) -> Result<String, String> {
    let project = open_project.ok_or("open a project first — the coding task writes into it")?;
    if let Some(expected) = expected
        && expected != project
    {
        return Err("Project changed; reopen the coding task in the intended project.".into());
    }
    if active_duplicates > 0 {
        return Err("an identical coding task is already running".into());
    }
    Ok(project.to_string())
}

/// Map a finished agent run onto the Dashboard's result, field for field. A
/// failed run stays failed and keeps its error; nothing is upgraded.
///
/// Kept for the result-mapping tests: background runs return their id at once,
/// so production no longer maps a finished result here.
#[cfg(test)]
pub fn coding_started_task(
    result: crate::code_agent::CodeAgentResult,
    goal: String,
) -> StartedTask {
    StartedTask {
        job_id: result.run_id,
        status: result.status,
        task_kind: "coding".to_string(),
        provider_id: result.provider_id,
        model: result.model,
        goal,
        summary: Some(result.summary),
        files_written: result
            .files_written
            .iter()
            .map(|file| file.rel_path.clone())
            .collect(),
        steps_used: Some(result.steps_used),
        error_message: result.error_message,
        plan_id: None,
    }
}

/// Does this job payload carry exactly this prompt?
///
/// Parsed rather than substring-matched: "Car model" must not match "Car model
/// 2", and `%`, `_` or punctuation are compared as literal text. Both the
/// image payload shape (`request.prompt`) and a bare `prompt` field are read, so
/// the check follows the payload the worker actually stored.
fn payload_has_prompt(payload_json: &str, prompt: &str) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(payload_json) else {
        return false;
    };
    let stored = value
        .get("request")
        .and_then(|request| request.get("prompt"))
        .or_else(|| value.get("prompt"))
        .and_then(|prompt| prompt.as_str());
    stored == Some(prompt)
}

/// True when the same prompt already has a queued or running job of this type.
///
/// This is the single duplicate rule `start_task` uses: finished jobs (completed
/// or failed) never block a new attempt, and a different prompt is always
/// accepted. Exposed for the tests so they exercise production behaviour rather
/// than a copy of it.
pub fn has_active_duplicate(
    db: &rusqlite::Connection,
    job_type: &str,
    prompt: &str,
) -> rusqlite::Result<bool> {
    let mut statement = db.prepare(
        "SELECT payload_json FROM jobs WHERE job_type=?1 AND status IN ('queued','running')",
    )?;
    let payloads =
        statement.query_map(rusqlite::params![job_type], |row| row.get::<_, String>(0))?;
    for payload in payloads {
        if payload_has_prompt(&payload?, prompt) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cloud_route() -> crate::model_strategy::CloudChoice {
        crate::model_strategy::CloudChoice {
            provider_id: "cloud.openrouter".into(),
            model: "qwen/qwen3-coder:free".into(),
            label: "OpenRouter".into(),
        }
    }

    fn offers(online: bool, key: bool, local_image: bool) -> Offers {
        Offers {
            online,
            cloud_coding: if key { vec![cloud_route()] } else { Vec::new() },
            gemini_image_model: key.then(|| "gemini-nano-banana-2.1".to_string()),
            local_llm: false,
            local_image,
            local_video: true,
            local_3d: true,
        }
    }

    #[test]
    fn goals_classify_into_the_task_family_they_name() {
        assert_eq!(
            classify("write a Unity controller script"),
            TaskKind::Coding
        );
        assert_eq!(
            classify("make a concept image of a cyber city"),
            TaskKind::Image
        );
        assert_eq!(
            classify("generate a short video clip of rain"),
            TaskKind::Video
        );
        assert_eq!(classify("produce a 3D model of a sword"), TaskKind::Model3d);
    }

    #[test]
    fn the_decision_uses_the_real_local_candidate_when_the_engine_is_on() {
        let decision = decide(
            "an image of a neon street",
            &offers(false, false, true),
            None,
            None,
        );
        assert_eq!(decision.task_kind, "image");
        assert_eq!(decision.candidates.len(), 1);
        let chosen = decision.selected.expect("a candidate");
        assert_eq!(chosen.provider_id, "local.a1111");
        assert!(decision.executable, "the local image job can be started");
        assert!(
            decision
                .evidence
                .iter()
                .any(|line| line.contains("local.a1111") || line.contains("Automatic1111"))
        );
    }

    #[test]
    fn no_available_engine_is_reported_instead_of_inventing_one() {
        let decision = decide(
            "an image of a neon street",
            &offers(false, false, false),
            None,
            None,
        );
        assert!(decision.candidates.is_empty());
        assert!(decision.selected.is_none());
        assert!(!decision.executable);
        assert!(decision.unsupported_reason.is_some());
    }

    #[test]
    fn an_unavailable_override_is_refused_rather_than_swapped_silently() {
        let decision = decide(
            "an image of a neon street",
            &offers(false, false, true),
            Some("cloud.gemini"),
            None,
        );
        assert!(
            decision.selected.is_none(),
            "the refused override must not fall back"
        );
        assert!(
            decision
                .unsupported_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("cloud.gemini"))
        );
    }

    #[test]
    fn a_wrong_model_for_the_chosen_provider_is_reported() {
        let decision = decide(
            "an image of a neon street",
            &offers(false, false, true),
            None,
            Some("some-other-model"),
        );
        assert!(!decision.executable);
        assert!(
            decision
                .unsupported_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("some-other-model"))
        );
    }

    #[test]
    fn coding_is_routed_but_not_executable_from_the_dashboard_yet() {
        let mut offers = offers(true, true, true);
        offers.local_llm = true;
        let decision = decide("refactor this controller", &offers, None, None);
        assert_eq!(decision.task_kind, "coding");
        assert!(
            decision.selected.is_some(),
            "a real candidate is still shown"
        );
        assert!(
            decision.executable,
            "a configured route makes coding runnable"
        );
        assert!(decision.execution_path.is_some());
    }

    #[test]
    fn ordinary_coding_words_are_not_image_requests() {
        for goal in [
            "smart refactor of the parser",
            "start the dev server again",
            "restart the worker after a crash",
            "add a statement to the logger",
            "make the asset imageable",
        ] {
            assert_eq!(classify(goal), TaskKind::Coding, "{goal} must be coding");
        }
    }

    #[test]
    fn real_media_requests_still_classify_by_medium() {
        assert_eq!(
            classify("generate an image of a neon street"),
            TaskKind::Image
        );
        assert_eq!(
            classify("Images for the store page, please"),
            TaskKind::Image
        );
        assert_eq!(
            classify("concept art of a ruined cathedral"),
            TaskKind::Image
        );
        assert_eq!(classify("render a texture for the wall"), TaskKind::Image);
        assert_eq!(classify("make a video of rain on glass"), TaskKind::Video);
        assert_eq!(
            classify("generate a 3D model of a sword"),
            TaskKind::Model3d
        );
        assert_eq!(classify("export the mesh as a glb"), TaskKind::Model3d);
    }

    #[test]
    fn a_medium_word_inside_another_word_does_not_match() {
        assert_eq!(classify("clipboard permission bug"), TaskKind::Coding);
        assert_eq!(classify("clean the collision bounds"), TaskKind::Coding);
        assert_eq!(
            classify("animationFrame counter overflow"),
            TaskKind::Coding
        );
    }

    fn jobs_db() -> rusqlite::Connection {
        let connection = rusqlite::Connection::open_in_memory().expect("in-memory db");
        connection
            .execute_batch(include_str!("../migrations/001_initial.sql"))
            .expect("initial schema");
        connection
            .execute_batch(include_str!("../migrations/002_assets.sql"))
            .expect("assets schema");
        for migration in [
            include_str!("../migrations/003_jobs.sql"),
            include_str!("../migrations/004_provider_diagnostic_jobs.sql"),
            include_str!("../migrations/005_image_generation.sql"),
            include_str!("../migrations/006_video_generation.sql"),
        ] {
            connection.execute_batch(migration).expect("jobs schema");
        }
        connection
    }

    fn insert_job(db: &rusqlite::Connection, id: &str, status: &str, prompt: &str) {
        let payload = serde_json::json!({
            "providerId": "local.a1111",
            "providerVersion": "1",
            "request": { "schemaVersion": 1, "prompt": prompt }
        })
        .to_string();
        db.execute(
            "INSERT INTO jobs (job_id, job_type, status, payload_json, payload_version, created_at_ms, updated_at_ms, max_attempts) VALUES (?1, ?2, ?3, ?4, 1, ?5, ?5, 5)",
            rusqlite::params![id, crate::image_generation::IMAGE_JOB_TYPE, status, payload, 1_i64],
        )
        .expect("insert job");
    }

    #[test]
    fn a_queued_or_running_job_with_the_same_prompt_is_a_duplicate() {
        let db = jobs_db();
        insert_job(&db, "job-q", "queued", "a neon street");
        insert_job(&db, "job-r", "running", "another scene");
        assert!(
            has_active_duplicate(
                &db,
                crate::image_generation::IMAGE_JOB_TYPE,
                "a neon street"
            )
            .unwrap()
        );
        assert!(
            has_active_duplicate(
                &db,
                crate::image_generation::IMAGE_JOB_TYPE,
                "another scene"
            )
            .unwrap()
        );
    }

    #[test]
    fn a_different_prompt_is_not_a_duplicate() {
        let db = jobs_db();
        insert_job(&db, "job-q", "queued", "a neon street");
        assert!(
            !has_active_duplicate(
                &db,
                crate::image_generation::IMAGE_JOB_TYPE,
                "a quiet forest"
            )
            .unwrap()
        );
        assert!(
            !has_active_duplicate(
                &db,
                crate::video_generation::VIDEO_JOB_TYPE,
                "a neon street"
            )
            .unwrap()
        );
    }

    #[test]
    fn finished_jobs_never_block_a_new_task() {
        for status in ["completed", "failed"] {
            let db = jobs_db();
            insert_job(&db, "job-done", status, "a neon street");
            assert!(
                !has_active_duplicate(
                    &db,
                    crate::image_generation::IMAGE_JOB_TYPE,
                    "a neon street"
                )
                .unwrap(),
                "{status} must not block a new task"
            );
        }
    }

    #[test]
    fn rejecting_a_duplicate_leaves_the_job_count_unchanged() {
        let db = jobs_db();
        insert_job(&db, "job-q", "queued", "a neon street");
        // The production branch: on a duplicate `start_task` returns before
        // inserting, so the row count stays at one.
        if !has_active_duplicate(
            &db,
            crate::image_generation::IMAGE_JOB_TYPE,
            "a neon street",
        )
        .unwrap()
        {
            insert_job(&db, "job-new", "queued", "a neon street");
        }
        let count: i64 = db
            .query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn explicit_code_intent_outranks_media_words() {
        for goal in [
            "Fix the image cache.",
            "Debug the image loader.",
            "Update the rendering pipeline.",
            "Fix video playback.",
            "Implement texture streaming.",
            "Refactor the model importer.",
            "Fix GLB file parsing.",
        ] {
            assert_eq!(classify(goal), TaskKind::Coding, "{goal} must be coding");
        }
    }

    #[test]
    fn generation_prompts_without_code_intent_stay_generation() {
        assert_eq!(classify("Generate an image of a car."), TaskKind::Image);
        assert_eq!(classify("Create a video of a forest."), TaskKind::Video);
        assert_eq!(
            classify("Generate a 3D model of a chair."),
            TaskKind::Model3d
        );
    }

    #[test]
    fn an_exact_prompt_is_a_duplicate_but_a_longer_one_is_not() {
        let db = jobs_db();
        insert_job(&db, "job-car", "queued", "Car model");
        assert!(
            has_active_duplicate(&db, crate::image_generation::IMAGE_JOB_TYPE, "Car model")
                .unwrap()
        );
        assert!(
            !has_active_duplicate(&db, crate::image_generation::IMAGE_JOB_TYPE, "Car model 2")
                .unwrap(),
            "a longer prompt must not match a shorter one"
        );
        assert!(
            !has_active_duplicate(&db, crate::image_generation::IMAGE_JOB_TYPE, "Car").unwrap(),
            "a prefix must not match the stored prompt"
        );
    }

    #[test]
    fn wildcards_and_punctuation_are_compared_as_literal_text() {
        for prompt in [
            "100% sunset",
            "snake_case scene",
            "O'Neil's tower!",
            "a_b c%d",
        ] {
            let db = jobs_db();
            insert_job(&db, "job-special", "queued", prompt);
            assert!(
                has_active_duplicate(&db, crate::image_generation::IMAGE_JOB_TYPE, prompt).unwrap(),
                "{prompt} must match itself"
            );
            let variant = prompt.replace('_', "x").replace('%', "y");
            if variant != prompt {
                assert!(
                    !has_active_duplicate(&db, crate::image_generation::IMAGE_JOB_TYPE, &variant)
                        .unwrap(),
                    "{prompt} must not match a wildcard-style variant"
                );
            }
        }
        // A `%` in the submitted prompt is not a wildcard for a stored one.
        let db = jobs_db();
        insert_job(&db, "job-pct", "queued", "100 sunsets");
        assert!(
            !has_active_duplicate(&db, crate::image_generation::IMAGE_JOB_TYPE, "100%").unwrap()
        );
    }

    #[test]
    fn a_payload_without_a_readable_prompt_never_blocks() {
        let db = jobs_db();
        db.execute(
            "INSERT INTO jobs (job_id, job_type, status, payload_json, payload_version, created_at_ms, updated_at_ms, max_attempts) VALUES ('job-bad', ?1, 'queued', 'not json', 1, 1, 1, 5)",
            rusqlite::params![crate::image_generation::IMAGE_JOB_TYPE],
        )
        .unwrap();
        assert!(
            !has_active_duplicate(&db, crate::image_generation::IMAGE_JOB_TYPE, "Car model")
                .unwrap()
        );
    }

    #[test]
    fn a_model_override_resolves_within_the_providers_candidates() {
        let mut offers = offers(true, true, false);
        offers.local_llm = true;
        // The same enabled provider, a second model it offers. The override
        // moves the pick inside that provider instead of being refused.
        offers
            .cloud_coding
            .push(crate::model_strategy::CloudChoice {
                provider_id: "cloud.openrouter".into(),
                model: "deepseek/deepseek-chat:free".into(),
                label: "OpenRouter".into(),
            });
        let decision = decide(
            "refactor the parser",
            &offers,
            None,
            Some("deepseek/deepseek-chat:free"),
        );
        let chosen = decision.selected.expect("a candidate");
        assert_eq!(chosen.provider_id, "cloud.openrouter");
        assert_eq!(chosen.model, "deepseek/deepseek-chat:free");
        assert!(decision.override_applied);
        assert!(decision.executable, "the seat has a real local route");
    }

    #[test]
    fn a_cloud_image_candidate_is_executable_from_the_card() {
        let decision = decide(
            "an image of a neon street",
            &offers(true, true, true),
            None,
            None,
        );
        assert_eq!(
            decision.selected.expect("a candidate").provider_id,
            "cloud.gemini"
        );
        assert!(
            decision.executable,
            "the cloud image adapter has a real job path"
        );
        assert!(
            decision
                .execution_path
                .as_deref()
                .is_some_and(|path| path.contains("cloud Gemini"))
        );
        assert_eq!(decision.unsupported_reason, None);

        // The local engine stays selectable and executable beside it.
        let overridden = decide(
            "an image of a neon street",
            &offers(true, true, true),
            Some("local.a1111"),
            None,
        );
        assert!(overridden.executable);
        assert!(
            overridden
                .execution_path
                .as_deref()
                .is_some_and(|path| path.contains("local"))
        );
    }

    #[test]
    fn coding_needs_a_real_model_route_to_be_executable() {
        let decision = decide(
            "refactor the parser",
            &offers(false, false, false),
            None,
            None,
        );
        assert_eq!(decision.task_kind, "coding");
        assert!(!decision.executable);
        assert!(
            decision
                .unsupported_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("no coding model"))
        );

        let mut local = offers(false, false, false);
        local.local_llm = true;
        assert!(decide("refactor the parser", &local, None, None).executable);
        assert!(
            decide(
                "refactor the parser",
                &offers(true, true, false),
                None,
                None
            )
            .executable
        );
    }

    fn finished_run(status: &str, error: Option<&str>) -> crate::code_agent::CodeAgentResult {
        crate::code_agent::CodeAgentResult {
            run_id: "run-1".into(),
            status: status.into(),
            provider_id: "custom".into(),
            model: "qwen2.5-coder".into(),
            is_fallback: false,
            started_at_ms: 1,
            finished_at_ms: 2,
            steps_used: 3,
            files_written: vec![crate::code_agent::CodeAgentFileWrite {
                rel_path: "src/player.rs".into(),
                bytes_written: 12,
                syntax_checked: true,
                syntax_check_passed: Some(true),
                syntax_error: None,
            }],
            steps: Vec::new(),
            summary: "changed the jump height".into(),
            error_message: error.map(str::to_string),
            retried_from_run_id: None,
        }
    }

    #[test]
    fn coding_dispatch_requires_an_open_project() {
        let error = coding_dispatch_target(None, None, 0).unwrap_err();
        assert!(error.contains("open a project first"), "{error}");
    }

    #[test]
    fn coding_dispatch_rejects_a_changed_project() {
        let error = coding_dispatch_target(Some("project-b"), Some("project-a"), 0).unwrap_err();
        assert!(error.contains("Project changed"), "{error}");
        assert_eq!(
            coding_dispatch_target(Some("project-a"), Some("project-a"), 0).unwrap(),
            "project-a"
        );
    }

    #[test]
    fn coding_dispatch_rejects_a_duplicate_running_task() {
        let error = coding_dispatch_target(Some("project-a"), None, 1).unwrap_err();
        assert!(error.contains("already running"), "{error}");
    }

    #[test]
    fn a_failed_agent_run_stays_failed_on_the_dashboard() {
        let task = coding_started_task(
            finished_run("failed", Some("model call failed")),
            "fix it".into(),
        );
        assert_eq!(task.status, "failed");
        assert_eq!(task.error_message.as_deref(), Some("model call failed"));
        assert_eq!(task.provider_id, "custom");
        assert_eq!(task.model, "qwen2.5-coder");
        assert_eq!(task.files_written, vec!["src/player.rs".to_string()]);
    }

    #[test]
    fn a_completed_agent_run_reports_what_it_wrote() {
        let task = coding_started_task(finished_run("completed", None), "fix it".into());
        assert_eq!(task.status, "completed");
        assert!(task.error_message.is_none());
        assert_eq!(task.steps_used, Some(3));
        assert_eq!(task.summary.as_deref(), Some("changed the jump height"));
    }

    #[test]
    fn coding_preview_marks_its_pick_as_advisory_with_the_real_route() {
        let mut local = offers(false, false, false);
        local.local_llm = true;
        let decision = decide("refactor the parser", &local, None, None)
            .with_execution_route(Some("Smart Auto — picks per turn".into()));
        assert!(decision.selection_is_advisory);
        assert_eq!(
            decision.execution_route.as_deref(),
            Some("Smart Auto — picks per turn")
        );

        let image = decide(
            "an image of a neon street",
            &offers(false, false, true),
            None,
            None,
        )
        .with_execution_route(Some("ignored".into()));
        assert!(!image.selection_is_advisory);
        assert!(image.execution_route.is_none());
    }

    #[test]
    fn a_coding_model_override_is_advisory_and_never_blocks_the_task() {
        let mut local = offers(false, false, false);
        local.local_llm = true;
        let decision = decide(
            "refactor the parser",
            &local,
            None,
            Some("qwen/qwen3-coder:free"),
        );
        assert!(
            decision.executable,
            "the advisory pick must not refuse the run"
        );
        assert!(decision.unsupported_reason.is_none());
    }

    fn media_offers(video: bool, model_3d: bool) -> Offers {
        Offers {
            online: false,
            cloud_coding: Vec::new(),
            gemini_image_model: None,
            local_llm: false,
            local_image: false,
            local_video: video,
            local_3d: model_3d,
        }
    }

    #[test]
    fn video_is_executable_from_the_dashboard_with_a_real_local_engine() {
        let decision = decide(
            "generate a short video of rain on glass",
            &media_offers(true, false),
            None,
            None,
        );
        assert_eq!(decision.task_kind, "video");
        assert_eq!(
            decision.provider_id.as_deref(),
            Some(crate::video_generation::PROVIDER_ID)
        );
        assert!(decision.executable);
        assert!(
            decision
                .execution_path
                .as_deref()
                .is_some_and(|path| path.contains("ComfyUI"))
        );
    }

    #[test]
    fn a_3d_asset_is_executable_from_the_dashboard_with_a_real_local_engine() {
        let decision = decide(
            "produce a 3D model of a sword",
            &media_offers(false, true),
            None,
            None,
        );
        assert_eq!(decision.task_kind, "model3d");
        assert_eq!(
            decision.provider_id.as_deref(),
            Some(crate::hunyuan_generation::HUNYUAN_PROVIDER_ID)
        );
        assert!(decision.executable);
        assert!(
            decision
                .execution_path
                .as_deref()
                .is_some_and(|path| path.contains("Hunyuan3D"))
        );
    }

    #[test]
    fn a_missing_engine_is_reported_instead_of_advertised() {
        let video = decide(
            "generate a short video of rain",
            &media_offers(false, false),
            None,
            None,
        );
        assert!(video.selected.is_none());
        assert!(!video.executable);
        assert!(video.unsupported_reason.is_some());

        let model = decide(
            "produce a 3D model of a sword",
            &media_offers(false, false),
            None,
            None,
        );
        assert!(model.selected.is_none());
        assert!(!model.executable);
        assert!(model.unsupported_reason.is_some());
    }
}
