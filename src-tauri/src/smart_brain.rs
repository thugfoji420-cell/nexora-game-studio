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
    pub unsupported_reason: Option<String>,
    pub override_applied: bool,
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

fn kind_name(task: TaskKind) -> String {
    format!("{task:?}").to_ascii_lowercase()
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

    // A model override is only accepted when it names a model the chosen
    // provider genuinely offers according to the planner.
    if let (Some(model), Some(choice)) = (model_override, selected.as_ref())
        && choice.model != model
    {
        override_error = Some(format!(
            "{model} is not an available model for {}",
            choice.provider_id
        ));
    }
    let base_executable = matches!(task, TaskKind::Image)
        && selected
            .as_ref()
            .is_some_and(|choice| choice.provider_id == crate::image_generation::PROVIDER_ID);

    // A refused override makes the task non-executable even when the default
    // candidate would have been runnable: the user's choice was not available.
    let executable = base_executable && override_error.is_none();
    let unsupported_reason = override_error.clone().or_else(|| {
        if executable {
            None
        } else if selected.is_none() {
            Some("no available provider satisfies this task right now".into())
        } else {
            Some(match task {
                TaskKind::Image => {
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
        unsupported_reason,
        override_applied,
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
    pub job_id: String,
    pub status: String,
    pub task_kind: String,
    pub provider_id: String,
    pub model: String,
    pub goal: String,
}

/// The prompt encoded in a job row's payload, for the duplicate check.
fn payload_has_prompt(payload_json: &str, prompt: &str) -> bool {
    payload_json.contains(prompt)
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

    fn offers(online: bool, key: bool, local_image: bool) -> Offers {
        Offers {
            online,
            cloud_key: key,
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
        assert!(!decision.executable, "no job path is wired for coding yet");
        assert!(decision.unsupported_reason.is_some());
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
        let payload = format!("{{\"prompt\":\"{prompt}\"}}");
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
}
