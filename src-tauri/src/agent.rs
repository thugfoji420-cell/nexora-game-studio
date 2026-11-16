//! The Nexora studio agent: turns one natural-language prompt into an
//! executable plan for the chat dashboard.
//!
//! Primary path: the configured LLM (OpenRouter/OpenAI/Anthropic/Gemini)
//! classifies intent and extracts generation parameters as JSON.
//! Fallback path: deterministic keyword heuristics, so the chat dashboard
//! keeps working with no API key configured or the network down.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::llm::{self, ChatMessage, ChatRequest, MessageRole};

pub const INTENTS: [&str; 8] = [
    "image",
    "video",
    "model3d",
    "full_pipeline",
    "chat",
    "asset_pack",
    "full_game",
    "code",
];
pub const QUALITIES: [&str; 3] = ["draft", "standard", "high"];

/// How long ONE classification attempt may take. The provider client allows an
/// HTTP call 180 s — a chat reply can genuinely need that — but intent
/// classification is a 400-token JSON answer: a model still silent after this
/// many seconds is not going to beat the built-in understanding.
pub const PLAN_ATTEMPT_BUDGET: Duration = Duration::from_secs(15);

/// The whole classification, every provider leg included. The chat composer
/// shows this as the ETA; past it the plan is heuristic and the reply is
/// written from the prompt alone, so one slow provider cannot freeze a message
/// for minutes.
pub const PLAN_TOTAL_BUDGET: Duration = Duration::from_secs(25);

/// Test builds shrink the budgets so the hung-provider regression test runs in
/// milliseconds instead of the real 25 s.
fn plan_attempt_budget() -> Duration {
    if cfg!(test) {
        Duration::from_millis(300)
    } else {
        PLAN_ATTEMPT_BUDGET
    }
}

fn plan_total_budget() -> Duration {
    if cfg!(test) {
        Duration::from_millis(900)
    } else {
        PLAN_TOTAL_BUDGET
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AgentPlan {
    /// One of `INTENTS`.
    pub intent: String,
    /// One-sentence description of what the agent will do.
    pub summary: String,
    /// Optimized English generation prompt for the target model.
    pub subject: String,
    pub negative_prompt: Option<String>,
    /// One of `QUALITIES`.
    pub quality: String,
    /// How many variants to generate (images only), 1-4.
    pub count: u32,
    /// Optional multi-step chain the agent executes autonomously, e.g.
    /// ["image", "model3d"] for an asset_pack: concept -> 3D -> approve -> Unity.
    #[serde(default)]
    pub steps: Vec<String>,
    /// For `code` plans: the target .cs file name (e.g. "CarController.cs").
    #[serde(default)]
    pub file_name: Option<String>,
    /// `llm` or `heuristic`.
    pub source: String,
    /// Provider that actually generated this plan (e.g. "gemini").
    /// `None` for heuristic fallbacks — the UI shows no badge then.
    #[serde(default)]
    pub plan_provider: Option<String>,
    /// Model that actually generated this plan (e.g. "openai/gpt-oss-20b").
    #[serde(default)]
    pub plan_model: Option<String>,
    /// True when the plan came from a provider other than the active one
    /// (auto-switch kicked in after a quota hit / network failure).
    #[serde(default)]
    pub plan_is_fallback: bool,
}

const SYSTEM_PROMPT: &str = r#"You are the Nexora Studio agent — an all-rounder app-building AI inside a production studio app. It can create games AND any other application (desktop, web, mobile) by generating assets and writing code for any platform/language.
LANGUAGE RULE: the user may write in ANY language (English, Urdu, Roman Urdu, Arabic, Spanish, Hindi, Chinese, ...). Detect the language the user wrote in and write the "summary" field in THAT SAME language. The "subject" field must ALWAYS be a polished English generation prompt optimized for image/video/3D models, regardless of the user's language.
CONTEXT RULES (most important — understand before you act):
- "chat" is the DEFAULT intent. Choose a generation intent ONLY when the user is explicitly asking you to CREATE or GENERATE something right now.
- Questions, how-to questions, explanations, opinions, advice, comparisons and general conversation are ALWAYS "chat" — even when they mention image, video, 3D, texture, model, game, code or generation words. "How do I make a texture?" is chat; "make a brick texture" is image.
- Read the conversation history for context: follow-ups like "haan bana do" or "ab iska 3D banao" refer to the previous message and its subject.
- If the request is ambiguous or you are not sure what the user wants, pick "chat" and ask one short clarifying question — never start a generation pipeline on a guess.
Classify the user's request into EXACTLY ONE intent:
- "image": the user wants only a 2D image / picture / concept art / texture.
- "video": the user wants only a video / animation / clip.
- "model3d": the user explicitly wants a 3D model generated directly (text-to-3D) with no concept stage.
- "full_pipeline": the user wants a complete, game-ready 3D asset (concept image -> 3D generation -> optimization). This is the default whenever they talk about making an asset/model/car/character/prop for their game.
- "asset_pack": the user wants a COMPLETE game-ready asset pack produced AUTONOMOUSLY from one subject — e.g. 'make me a full asset pack of this car', 'complete game-ready pack'. The agent will run every step itself: concept image -> approve -> 3D generation -> optimization -> approve -> Unity deploy. Use it when the user asks for the whole thing end-to-end, not just one asset. You may add an optional "steps" array to customize the chain, e.g. ["image","video","model3d"] — valid step intents are image, video, model3d (no chat, max 4 steps).
- "full_game": the user wants a COMPLETE, ready-to-play GAME built end-to-end from one prompt — game design + gameplay code + hero assets assembled into their installed game engine. Use for 'full game banao', 'complete ready-to-play game', 'make me a whole AAA game', 'ready to play game just on one prompt'.
- "code": the user wants code written or edited for ANY kind of application — there is no platform or genre limit: desktop apps, web apps and sites, mobile apps (Flutter/Dart, Kotlin, Swift), games and game tools, CLI tools, APIs and servers, bots, browser extensions, plugins/mods, scripts and automation, databases, embedded/Arduino, machine-learning scripts (Unity/C#, Python, JS/TS, Rust, Go, PHP, Ruby, Lua, ...). Set "subject" to a precise English description of what the code must do, and set "fileName" to a sensible relative path with the RIGHT extension for the language (e.g. "CarController.cs", "src/main.py", "lib/main.dart", "src/app.ts", "index.html"). If the user names an existing file to edit, use that exact path.
- "chat": the default — a general question, advice, discussion, how-to, or anything with no explicit asset or code to create right now.
Reply with ONLY a JSON object, no markdown, no commentary:
{"intent":"image|video|model3d|full_pipeline|asset_pack|full_game|code|chat","subject":"<one-line English generation prompt describing the subject, optimized for the target generator>","negativePrompt":"<short comma-separated list or empty string>","quality":"draft|standard|high","count":1,"steps":[],"fileName":null,"summary":"<one short sentence in the USER'S language describing what you will do>"}"#;

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

/// Whole-word match (ASCII/alphanumeric word boundaries). Used for short
/// nouns like "app" or "game" where substring matching would misfire
/// ("apple pie" must not count as "app").
fn contains_word(haystack: &str, needles: &[&str]) -> bool {
    haystack
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| !word.is_empty() && needles.contains(&word))
}

fn strip_fillers(prompt: &str) -> String {
    let fillers = [
        "please", "sirf", "only", "just", "make", "create", "generate", "bana do", "banado",
        "banao", "bana", "chahiye", "mujhe", "kar do", "kardo", "ek ", "a ", "an ", "me ",
        "mujhay",
    ];
    let mut cleaned = prompt.trim().to_string();
    for filler in fillers {
        // Re-lowercase after every cut: the old stale `lower` kept the
        // pre-cut text, so "make an calculator" only lost "make " and kept
        // the broken "an " article ("an calculator").
        let lower = cleaned.to_lowercase();
        if lower.starts_with(filler) {
            let cut = filler.len();
            if cleaned.len() > cut {
                cleaned = cleaned[cut..].trim().to_string();
            }
        }
    }
    if cleaned.is_empty() {
        prompt.trim().to_string()
    } else {
        cleaned
    }
}

// ---- Shared planner vocabulary -----------------------------------------
// Used by both `heuristic_plan` and the plan arbiter so the fallback and the
// last-line brain check can never disagree about what "build me an app" means.

/// Words that ORDER work ("make a car", "banao ek car"). "chahiye" is NOT
/// one of them — "mujhy help chahiye" is conversation, not a job ticket.
/// `WISH_WORDS` below gives "want/need" its own, guarded meaning.
const CREATE_VERBS: &[&str] = &["make", "create", "generate", "banao", "banado", "bana do"];
/// "want/need" expressions. Only a creation signal when the prompt also
/// names WHAT to create ("mujhy ek 3d character chahiye") — never for bare
/// conversation ("mujhy help chahiye", "kya karna chahiye?").
const WISH_WORDS: &[&str] = &["chahiye", "chahta", "chahte"];
const CODE_EDIT_VERBS: &[&str] = &[
    "likho",
    "write",
    "edit",
    "fix",
    "update",
    "refactor",
    "theek",
    "optimize the code",
    "likh",
    "solve",
    "resolve",
    // REA workflow: understanding another app is a code-agent task.
    "reverse engineer",
    "reverse-engineer",
    "decompile",
    "disassemble",
];
const BUILD_VERBS: &[&str] = &["build", "develop", "design"];
/// Sentence-initial question words — the user is asking, not ordering.
/// Bare "kia"/"kab" deliberately stay out: "Kia sportage asset banao" and
/// "kabab recipe image banao" are work orders, not questions.
const QUESTION_STARTS: &[&str] = &[
    "how",
    "what",
    "why",
    "where",
    "when",
    "which",
    "who",
    "kaise",
    "kaisay",
    "kaisa",
    "kaisi",
    "kese",
    "kya",
    "kyun",
    "kyon",
    "kyu",
    "batao",
    "btao",
    "mujhe batao",
    "mujhy batao",
    "samjhao",
    "explain",
    "describe",
];

// Concrete application/tool nouns — "make an calculator", "calculator banao",
// "snake game", "todo app": the user wants a WORKING program, never a picture
// of one. Word-matched so "apple pie" is not an app.
const APP_NOUNS: &[&str] = &[
    "calculator",
    "calc",
    "clock",
    "timer",
    "stopwatch",
    "calendar",
    "todo",
    "notepad",
    "quiz",
    "counter",
    "converter",
    "paint",
    "editor",
    "dashboard",
    "chatbot",
    "browser",
    "player",
    "game",
    "app",
    "application",
    "website",
    "tool",
    "software",
    "program",
];
// Asset context keeps those prompts in the asset pipeline ("game asset",
// "3d model", "texture") — and phrases like "game banao" still route to
// the full_game pipeline because that branch runs first.
const ASSET_CONTEXT_WORDS: &[&str] = &[
    "asset",
    "texture",
    "sprite",
    "model",
    "mesh",
    "character",
    "game-ready",
    "game ready",
    "concept",
    "poster",
];

fn wants_image_words(lower: &str) -> bool {
    contains_any(
        lower,
        &[
            "image",
            "picture",
            "photo",
            "concept art",
            "poster",
            "texture",
            "2d",
        ],
    )
}

fn wants_video_words(lower: &str) -> bool {
    contains_any(lower, &["video", "animation", "animate", "clip", "movie"])
}

/// Words that strongly imply a game-ready 3D asset (full-pipeline target).
fn strong_3d_words(lower: &str) -> bool {
    contains_any(
        lower,
        &[
            "3d",
            "model",
            "mesh",
            "glb",
            "asset",
            "game asset",
            "character model",
        ],
    )
}

fn direct_3d_words(lower: &str) -> bool {
    contains_any(lower, &["direct 3d", "text to 3d", "text-to-3d"])
}

/// "Full game, one prompt" requests: design + gameplay code + hero asset,
/// assembled into the installed engine and ready to press Play.
fn wants_full_game_words(lower: &str) -> bool {
    contains_any(
        lower,
        &[
            "full game",
            "complete game",
            "whole game",
            "ready to play",
            "ready-to-play",
            "game banao",
            "game banado",
            "game bana",
            "poora game",
            "pura game",
            "end to end game",
            "aaa game",
        ],
    ) && !contains_any(lower, &["game-ready", "game ready", "asset pack"])
}

/// "Complete game-ready asset pack" style requests: the agent runs every
/// step autonomously (image -> approve -> 3D -> approve -> Unity).
fn wants_pack_words(lower: &str) -> bool {
    contains_any(
        lower,
        &[
            "asset pack",
            "pack",
            "poora",
            "pura",
            "complete",
            "sab kuch",
            "full set",
            "game ready set",
            "end to end",
        ],
    )
}

/// Code requests for ANY platform: "car controller script banao",
/// "fix the bug in my project", "mera flutter project theek karo",
/// "mobile app banao", "website banao" — app/website words now count as
/// code intent (the earlier list only knew C#/Unity keywords, so app
/// requests fell through to the asset pipeline).
fn wants_code_words(lower: &str) -> bool {
    contains_any(
        lower,
        &[
            "script",
            "reverse engineer",
            "reverse-engineer",
            "decompile",
            "disassemble",
            "c#",
            "csharp",
            "monobehaviour",
            "update method",
            "code likho",
            "code banao",
            "code likh",
            "bug",
            "error",
            "issue",
            "warning",
            "crash",
            "exception",
            "app banao",
            "app bana",
            "application banao",
            "application bana",
            "mobile app",
            "web app",
            "website",
            "web site",
            "flutter",
            "kotlin",
            "swift",
            "react",
            "html",
            "python program",
            "desktop app",
            "extension",
            "plugin",
            "software",
            "tool likho",
            "tool banao",
        ],
    ) || contains_word(
        // Whole-word platform / app-type vocabulary — any kind of software:
        // "build a REST api", "develop a telegram bot", "php website banao",
        // "make a launcher for minecraft". Word matching keeps short words
        // like "api" out of "capital".
        lower,
        &[
            "api",
            "bot",
            "cli",
            "apk",
            "android",
            "ios",
            "server",
            "backend",
            "frontend",
            "php",
            "ruby",
            "lua",
            "zig",
            "scala",
            "elixir",
            "haskell",
            "vue",
            "svelte",
            "angular",
            "node",
            "django",
            "flask",
            "spring",
            "laravel",
            "rails",
            "electron",
            "unreal",
            "godot",
            "minecraft",
            "roblox",
            "arduino",
            "raspberry",
            "telegram",
            "discord",
            "automation",
            "scraper",
            "emulator",
            "compiler",
            "interpreter",
            "launcher",
            "database",
        ],
    )
}

/// App/tool nouns with the asset-context guard (see APP_NOUNS docs).
fn app_noun_words(lower: &str) -> bool {
    contains_word(lower, APP_NOUNS) && !contains_any(lower, ASSET_CONTEXT_WORDS)
}

/// A concrete thing to create — media, software or 3D/asset words. Tells a
/// real work order ("make a video", "mujhy ek 3d character chahiye") apart
/// from conversation that merely uses want/create words ("help chahiye").
fn target_anchor(lower: &str) -> bool {
    wants_image_words(lower)
        || wants_video_words(lower)
        || strong_3d_words(lower)
        || direct_3d_words(lower)
        || wants_code_words(lower)
        || wants_full_game_words(lower)
        || wants_pack_words(lower)
        || app_noun_words(lower)
}

/// Explicit "do it" signal: a create verb, or a want word naming its target.
/// "chahiye" alone never qualifies.
fn creation_signal(lower: &str) -> bool {
    contains_any(lower, CREATE_VERBS) || (contains_any(lower, WISH_WORDS) && target_anchor(lower))
}

// ---- Question detection ------------------------------------------------
// The brain must UNDERSTAND before it acts: questions, how-to requests and
// plain conversation are chat — never a job ticket for the media pipelines.

/// Roman-Urdu interrogatives — anywhere in the sentence they mean the user
/// is ASKING ("image kaise generate karein?" is a how-to question, never an
/// image job), so they win over every keyword in the prompt.
const ROMAN_QUESTION_WORDS: &[&str] = &[
    "kaise", "kaisay", "kaisa", "kaisi", "kese", "kyun", "kyon", "kyu", "kahan", "kab", "batao",
    "btao", "bataye",
];
const ROMAN_QUESTION_PHRASES: &[&str] = &[
    "bata do",
    "bata de",
    "bata sakte",
    "mujhe batao",
    "mujhy batao",
    "k ni",
    "k nahi",
    "k nai",
    "hai ya nahi",
    "kis tarah",
    "kis tarike",
];
const ENGLISH_QUESTION_WORDS: &[&str] = &["how", "what", "why", "where", "when", "which", "who"];

/// True when the prompt is asking something rather than ordering work.
///
/// Sentence-initial question words and Roman-Urdu interrogatives are
/// decisive. Mid-sentence English question words and "?" yield only to an
/// explicit work order that names its target ("make a video of how a car
/// works" is still a video job).
pub fn is_question_like(prompt: &str) -> bool {
    let lower = prompt.to_lowercase();
    if QUESTION_STARTS.iter().any(|q| lower.starts_with(q)) {
        return true;
    }
    if contains_word(&lower, ROMAN_QUESTION_WORDS) || contains_any(&lower, ROMAN_QUESTION_PHRASES) {
        return true;
    }
    if !contains_word(&lower, ENGLISH_QUESTION_WORDS) && !lower.contains('?') {
        return false;
    }
    !(creation_signal(&lower) && target_anchor(&lower))
}

/// Unambiguous "build me a working application/tool" signal: an app noun
/// with a build/create/edit verb, not a question and not asset context.
/// Narrow on purpose — noisy words ("error", "bug") must never override a
/// planner, only prompts that name the program to build.
pub fn strong_app_build_signal(prompt: &str) -> bool {
    let lower = prompt.to_lowercase();
    if !contains_word(&lower, APP_NOUNS) || contains_any(&lower, ASSET_CONTEXT_WORDS) {
        return false;
    }
    (creation_signal(&lower)
        || contains_any(&lower, CODE_EDIT_VERBS)
        || contains_any(&lower, BUILD_VERBS))
        && !QUESTION_STARTS.iter().any(|q| lower.starts_with(q))
}

/// Plan arbitration — the last-line brain check that runs on top of ANY
/// model's plan. When the prompt unambiguously asks for a working
/// application ("make an calculator"), a media plan is a misreading and the
/// app is built instead of drawn. Every other plan passes through untouched.
pub fn arbitrate_plan(mut plan: AgentPlan, prompt: &str) -> AgentPlan {
    if plan.intent != "code" && strong_app_build_signal(prompt) {
        let judged = heuristic_plan(prompt);
        plan.intent = "code".to_string();
        plan.summary = judged.summary;
        plan.subject = judged.subject;
        plan.steps.clear();
    } else if plan.intent != "chat" && is_question_like(prompt) {
        // The other half of the same brain check: a question never starts a
        // pipeline. A model that reads "kya tum video bana sakte ho?" as a
        // video job (or "image kaise generate karein?" as an image job) is
        // misreading the user — answer like a chatbot instead.
        let judged = heuristic_plan(prompt);
        plan.intent = "chat".to_string();
        plan.summary = judged.summary;
        plan.steps.clear();
    }
    plan
}

/// Deterministic fallback planner — no network, no API key required.
pub fn heuristic_plan(prompt: &str) -> AgentPlan {
    let lower = prompt.to_lowercase();
    let wants_video = wants_video_words(&lower);
    let wants_image = wants_image_words(&lower);
    let strong_3d = strong_3d_words(&lower);
    let only_marker = contains_any(&lower, &["only", "sirf", "just", "solely"]);
    let direct_3d = direct_3d_words(&lower);
    let wants_full_game = wants_full_game_words(&lower);
    let wants_pack = wants_pack_words(&lower);
    let wants_code = wants_code_words(&lower);
    let wants_app_noun = app_noun_words(&lower);
    let wants_build = contains_any(&lower, BUILD_VERBS);
    let wants_code_edit = contains_any(&lower, CODE_EDIT_VERBS);
    // "Do it" signal: a real create verb, or "chahiye" WITH a named target
    // ("mujhy ek 3d character chahiye") — bare "help chahiye" is talk.
    let wants_create = creation_signal(&lower);
    // The brain understands before it acts: questions and how-to requests
    // are conversation, never a pipeline ticket ("image kaise generate
    // karein?"). See `is_question_like` for the work-order escape.
    let question_like = is_question_like(prompt);
    // Greetings and small talk ("hi", "hello there", "assalam o alaikum") must
    // never trigger an asset pipeline — route them to chat.
    let normalized = lower.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    let is_greeting = lower.split_whitespace().count() <= 3
        && [
            "hi",
            "hello",
            "hey",
            "yo",
            "sup",
            "hola",
            "salam",
            "assalam",
            "asalam",
            "aoa",
            "namaste",
            "greetings",
        ]
        .iter()
        .any(|g| normalized == *g || normalized.starts_with(&format!("{g} ")));

    // Priority: greetings and questions are always conversation. Then an
    // explicit "sirf/only" scope wins, then the media type the prompt names,
    // then code/app work, then 3D asset work, then — only for explicit
    // creation requests — the full pipeline. Anything else that looks like
    // conversation stays in chat instead of spawning jobs.
    let intent = if is_greeting || question_like {
        "chat"
    } else if wants_image && only_marker {
        "image"
    } else if wants_video && (only_marker || !wants_image) {
        "video"
    } else if wants_image {
        "image"
        // Explicit app/website/software words WIN over asset keywords —
        // "mobile app banao jis me alarm ho" is code, not a 3D pipeline.
    } else if wants_code && (wants_create || wants_code_edit) {
        "code"
    } else if wants_full_game {
        "full_game"
    } else if (wants_app_noun || wants_code) && (wants_create || wants_code_edit || wants_build) {
        // "make an calculator" / "calculator banao" / "build a clock" /
        // "build a REST api" — build the actual program instead of falling
        // through to the image pipeline. Real questions ("what is a
        // calculator?") already routed to chat above.
        "code"
    } else if wants_pack && wants_create {
        "asset_pack"
    } else if strong_3d {
        "full_pipeline"
    } else if direct_3d {
        "model3d"
    } else if wants_create {
        "full_pipeline"
    } else {
        "chat"
    };

    let quality = if contains_any(
        &lower,
        &[
            "aaa",
            "best",
            "highest",
            "high quality",
            "game ready",
            "game-ready",
            "premium",
            "top quality",
        ],
    ) {
        "high"
    } else if contains_any(
        &lower,
        &["draft", "quick", "fast", "test", "rough", "jaldi"],
    ) {
        "draft"
    } else if intent == "full_pipeline" || intent == "model3d" || intent == "full_game" {
        "high"
    } else {
        "standard"
    };

    let subject = strip_fillers(prompt);
    let summary = match intent {
        "image" => format!("I will generate a single image: \"{subject}\" ({quality})."),
        "video" => format!("I will generate a single video: \"{subject}\" ({quality})."),
        "model3d" => {
            format!("I will generate a direct 3D model (text-to-3D): \"{subject}\" ({quality}).")
        }
        "chat" => "This is a question — I will do my best to answer it.".to_string(),
        "asset_pack" => format!(
            "Complete asset pack, run fully autonomously: concept image → approve → 3D generation → optimization → approve → Unity deploy. Subject: \"{subject}\" ({quality})."
        ),
        "code" => format!(
            "I will write complete code for the requested platform (Unity/C#, Flutter/Dart, Kotlin, Swift, web, Python, desktop — whatever the request names): \"{subject}\". It saves into your workspace when you approve."
        ),
        "full_game" => format!(
            "Complete game, one prompt: design → gameplay code → hero assets, assembled into your installed engine ready to press Play. Subject: \"{subject}\" ({quality})."
        ),
        _ => format!(
            "Full pipeline: concept image → 3D generation → optimization, then approve and send to Unity. Subject: \"{subject}\" ({quality})."
        ),
    };

    let steps: Vec<String> = if intent == "asset_pack" || intent == "full_game" {
        if wants_video {
            vec!["image".into(), "video".into(), "model3d".into()]
        } else {
            vec!["image".into(), "model3d".into()]
        }
    } else {
        Vec::new()
    };

    AgentPlan {
        intent: intent.to_string(),
        summary,
        subject,
        negative_prompt: Some(
            "blurry, ugly, deformed, low quality, artifacts, distorted, noisy, watermark".into(),
        ),
        quality: quality.to_string(),
        count: 1,
        steps,
        file_name: None,
        source: "heuristic".into(),
        plan_provider: None,
        plan_model: None,
        plan_is_fallback: false,
    }
}

fn parse_plan_json(text: &str) -> Option<AgentPlan> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    let value: serde_json::Value = serde_json::from_str(&text[start..=end]).ok()?;

    let intent = value.get("intent")?.as_str()?.trim().to_lowercase();
    if !INTENTS.contains(&intent.as_str()) {
        return None;
    }
    let subject = value
        .get("subject")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let quality = value
        .get("quality")
        .and_then(|v| v.as_str())
        .map(|q| q.trim().to_lowercase())
        .filter(|q| QUALITIES.contains(&q.as_str()))
        .unwrap_or_else(|| {
            if intent == "image" || intent == "video" {
                "standard".into()
            } else {
                "high".into()
            }
        });
    let count = value
        .get("count")
        .and_then(|v| v.as_u64())
        .map(|c| c.clamp(1, 4) as u32)
        .unwrap_or(1);
    let negative_prompt = value
        .get("negativePrompt")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let summary = value
        .get("summary")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Plan: {intent} — {subject}"));

    let mut steps: Vec<String> = value
        .get("steps")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|s| s.as_str())
                .map(|s| s.trim().to_lowercase())
                .filter(|s| matches!(s.as_str(), "image" | "video" | "model3d"))
                .take(4)
                .collect()
        })
        .unwrap_or_default();
    if (intent == "asset_pack" || intent == "full_game") && steps.is_empty() {
        steps = vec!["image".to_string(), "model3d".to_string()];
    }

    let file_name = value
        .get("fileName")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    Some(AgentPlan {
        intent,
        summary,
        subject,
        negative_prompt,
        quality,
        count,
        steps,
        file_name,
        source: "llm".into(),
        plan_provider: None,
        plan_model: None,
        plan_is_fallback: false,
    })
}

/// Compact a conversation history for LLM context: keep only the most recent
/// `max_messages` entries and cap each message's length so long sessions stay
/// within token budgets.
pub fn trim_history(
    history: &[ChatMessage],
    max_messages: usize,
    max_chars: usize,
) -> Vec<ChatMessage> {
    history
        .iter()
        .rev()
        .take(max_messages)
        .rev()
        .map(|m| ChatMessage {
            role: m.role.clone(),
            content: {
                let chars: Vec<char> = m.content.chars().collect();
                if chars.len() > max_chars {
                    format!("{}…", chars[..max_chars].iter().collect::<String>())
                } else {
                    m.content.clone()
                }
            },
        })
        .collect()
}

/// Ask the configured LLM to interpret the prompt, with recent conversation
/// context so follow-ups ("ab is car ka 3D banao") resolve correctly.
///
/// Tries the active provider first; on transient failures (rate limit / 503 /
/// network / timeout) it walks the other configured providers before giving up.
/// Returns `None` only when every provider fails or the JSON is unparseable.
pub async fn llm_plan(
    config: &llm::LlmConfig,
    prompt: &str,
    history: &[ChatMessage],
) -> Option<AgentPlan> {
    let mut messages = vec![ChatMessage {
        role: MessageRole::System,
        content: SYSTEM_PROMPT.to_string(),
    }];
    messages.extend(trim_history(history, 16, 600));
    messages.push(ChatMessage {
        role: MessageRole::User,
        content: prompt.to_string(),
    });
    let request = ChatRequest {
        messages,
        max_tokens: Some(400),
        temperature: Some(0.2),
    };
    let deadline = Instant::now() + plan_total_budget();

    // Try every configured provider in ranked order: active first, then
    // free-tier + capability ranked alternatives. The ranked list also swaps
    // in each provider's best free-tier model automatically, so a quota hit
    // on one model lands on the best available replacement.
    //
    // When the user disabled auto-switching, the chain is empty — fall back
    // to a single-provider try (active only, its own saved model).
    let fallback_order = llm::ranked_fallback_configs(config);
    let single_provider: Vec<llm::LlmProviderConfig> = if fallback_order.is_empty() {
        config.get_active().cloned().into_iter().collect()
    } else {
        Vec::new()
    };
    let chain: &[llm::LlmProviderConfig] = if fallback_order.is_empty() {
        &single_provider
    } else {
        &fallback_order
    };

    // The first entry of the ranked chain is the active provider; anything
    // past it is an auto-switch fallback worth surfacing in the UI.
    let active_pid = config.active_provider.clone();
    let mut first_try = true;
    for provider_cfg in chain {
        let trial_config = llm::LlmConfig {
            active_provider: provider_cfg.provider.clone(),
            providers: {
                let mut m = std::collections::HashMap::new();
                m.insert(provider_cfg.provider.clone(), provider_cfg.clone());
                m
            },
            // Carried through so the quota auto-pick inside llm::chat
            // honors the user's auto-switch switch per leg. The trial already
            // picked its provider — nothing walks a chain here.
            auto_switch_on_quota_hit: config.auto_switch_on_quota_hit,
        };
        // Budget guard: classification is a small JSON answer, so a provider
        // that is merely slow must not consume the chat's whole request
        // timeout. Each leg gets `plan_attempt_budget`, and the chain as a
        // whole never exceeds `plan_total_budget`.
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            tracing::warn!(
                "llm_plan budget spent before trying {provider} — falling back to the built-in understanding",
                provider = provider_cfg.provider.to_string(),
            );
            break;
        }
        let attempt = tokio::time::timeout(
            remaining.min(plan_attempt_budget()),
            llm::chat(&trial_config, request.clone()),
        )
        .await;
        let response = match attempt {
            Ok(Ok(resp)) => resp,
            Err(_) => {
                tracing::warn!(
                    "llm_plan attempt timed out: provider={provider} budget_ms={budget}",
                    provider = provider_cfg.provider.to_string(),
                    budget = remaining.min(plan_attempt_budget()).as_millis(),
                );
                first_try = false;
                continue;
            }
            Ok(Err(err)) => {
                // Transient failures are worth retrying on another provider.
                // Permanent auth / config problems are not — skip to the next.
                let transient = matches!(err.error_type.as_str(), "rate_limit" | "network");
                tracing::warn!(
                    "llm_plan provider failed: provider={provider} error_type={error_type} retry={retry}",
                    provider = provider_cfg.provider.to_string(),
                    error_type = err.error_type,
                    retry = transient,
                );
                if !transient {
                    // Auth or config issue — this provider won't work, skip.
                    continue;
                }
                // Rate limit / network glitch — fall through to next provider.
                continue;
            }
        };
        if let Some(mut plan) = parse_plan_json(&response.content) {
            plan.plan_provider = Some(provider_cfg.provider.to_string());
            plan.plan_model = Some(response.model);
            plan.plan_is_fallback = !first_try && provider_cfg.provider != active_pid;
            return Some(plan);
        }
        first_try = false;
    }
    None
}

/// Full interpret path with fallback. Never fails for non-empty prompts.
pub async fn interpret(
    config: &llm::LlmConfig,
    prompt: &str,
    history: &[ChatMessage],
) -> AgentPlan {
    if let Some(plan) = llm_plan(config, prompt, history).await {
        // Plan arbitration: a model that misreads "make an calculator" as an
        // image plan loses to the deterministic brain check — the app is
        // always built, never drawn.
        return arbitrate_plan(plan, prompt);
    }
    heuristic_plan(prompt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_keywords_route_to_video() {
        let plan = heuristic_plan("make a short video of a racing car on neon highway");
        assert_eq!(plan.intent, "video");
        assert_eq!(plan.quality, "standard");
    }

    #[test]
    fn image_only_prompts_route_to_image() {
        let plan = heuristic_plan("sirf ek picture banao neon car ka concept art");
        assert_eq!(plan.intent, "image");
    }

    #[test]
    fn full_game_requests_route_to_the_full_game_intent() {
        for text in [
            "full game banao neon racing ki, AAA quality",
            "make me a complete ready-to-play game about a ninja",
            "i want a full game just on one prompt",
        ] {
            let plan = heuristic_plan(text);
            assert_eq!(plan.intent, "full_game", "{text:?} must route to full_game");
            assert_eq!(
                plan.quality, "high",
                "{text:?} must default to high quality"
            );
            assert_eq!(plan.steps, vec!["image", "model3d"]);
        }
    }

    #[test]
    fn game_asset_prompts_do_not_hijack_the_full_game_intent() {
        // "game-ready asset" work is still the asset pipeline, not a whole game.
        let plan = heuristic_plan("make a game ready 3d car asset");
        assert_eq!(plan.intent, "full_pipeline");
        let pack = heuristic_plan("make me an asset pack, complete game ready set");
        assert_eq!(pack.intent, "asset_pack");
    }

    #[test]
    fn three_d_assets_default_to_full_pipeline_at_high_quality() {
        let plan = heuristic_plan("make a 3d car asset for my game, AAA quality");
        assert_eq!(plan.intent, "full_pipeline");
        assert_eq!(plan.quality, "high");
    }

    #[test]
    fn draft_keywords_lower_quality() {
        let plan = heuristic_plan("quick draft test of a 3d prop");
        assert_eq!(plan.quality, "draft");
    }

    #[test]
    fn questions_route_to_chat() {
        let plan = heuristic_plan("how do I set up a Unity project for my assets?");
        assert_eq!(plan.intent, "chat");
    }

    #[test]
    fn greetings_route_to_chat_never_pipeline() {
        for text in [
            "HI",
            "hi",
            "Hello!",
            "hey there",
            "assalam o alaikum",
            "Salam bhai",
        ] {
            let plan = heuristic_plan(text);
            assert_eq!(plan.intent, "chat", "greeting {text:?} must route to chat");
        }
    }

    #[test]
    fn roman_urdu_questions_beat_3d_keyword() {
        let plan = heuristic_plan(
            "mujhy yeh batao k es nexora gaming studio ki 3d quality AAA class games ko match karti he k ni",
        );
        assert_eq!(plan.intent, "chat");
    }

    #[test]
    fn media_questions_never_start_pipelines() {
        // The reported bug: any text mentioning image/video/3D words started
        // a generation pipeline instead of understanding the question.
        for text in [
            "image kaise generate karein?",
            "photo kaise banate hain?",
            "texture banana kaise seekhein?",
            "kya tum video bana sakte ho?",
            "how do I generate an image of a car?",
            "what is this 3d model?",
        ] {
            let plan = heuristic_plan(text);
            assert_eq!(plan.intent, "chat", "{text:?} must route to chat");
        }
    }

    #[test]
    fn conversational_wants_never_start_pipelines() {
        // "chahiye" is a want word, not a work order — without a named
        // target it is conversation ("help chahiye"), never the pipeline.
        for text in [
            "mujhy aap ki help chahiye",
            "yeh janna chahiye ke game kaise banti he",
            "kya karna chahiye is project me?",
        ] {
            let plan = heuristic_plan(text);
            assert_eq!(plan.intent, "chat", "{text:?} must route to chat");
        }
    }

    #[test]
    fn wants_with_a_named_target_still_create() {
        // "chahiye" WITH a target is a real request — keep creating.
        let plan = heuristic_plan("mujhy ek 3d character chahiye");
        assert_eq!(plan.intent, "full_pipeline");
    }

    #[test]
    fn question_phrased_work_orders_still_run() {
        // An order with a question word inside is still an order.
        let plan = heuristic_plan("make a video of how a paper plane flies");
        assert_eq!(plan.intent, "video");
    }

    #[test]
    fn arbitration_downgrades_media_plans_for_questions() {
        // The LLM half of the same bug: a model that reads a question as a
        // media job loses to the brain check — the agent answers instead.
        let video = parse_plan_json(
            r#"{"intent":"video","subject":"talking head","quality":"standard","count":1,"summary":"Video"}"#,
        )
        .unwrap();
        assert_eq!(
            arbitrate_plan(video, "kya tum video bana sakte ho?").intent,
            "chat"
        );
        let image = parse_plan_json(
            r#"{"intent":"image","subject":"a glowing render","quality":"standard","count":1,"summary":"Image"}"#,
        )
        .unwrap();
        assert_eq!(
            arbitrate_plan(image, "image kaise generate karein?").intent,
            "chat"
        );
    }

    #[test]
    fn unknown_conversation_defaults_to_chat_not_pipeline() {
        let plan = heuristic_plan("tum kaise ho");
        assert_eq!(plan.intent, "chat");
    }

    #[test]
    fn explicit_create_still_runs_pipeline() {
        let plan = heuristic_plan("Make a neon sports car, AAA quality");
        assert_eq!(plan.intent, "full_pipeline");
    }

    #[test]
    fn asset_pack_requests_get_autonomous_chain() {
        let plan = heuristic_plan("is car ka complete game-ready asset pack banao");
        assert_eq!(plan.intent, "asset_pack");
        assert_eq!(plan.steps, vec!["image".to_string(), "model3d".to_string()]);
    }

    #[test]
    fn trim_history_keeps_recent_and_caps_length() {
        let history = (0..30)
            .map(|i| ChatMessage {
                role: if i % 2 == 0 {
                    MessageRole::User
                } else {
                    MessageRole::Assistant
                },
                content: format!("msg {:02} {}", i, "x".repeat(1000)),
            })
            .collect::<Vec<_>>();
        let trimmed = trim_history(&history, 10, 40);
        assert_eq!(trimmed.len(), 10);
        // Keeps the most recent messages in original order.
        assert!(trimmed[0].content.starts_with("msg 20"));
        assert!(trimmed[9].content.starts_with("msg 29"));
        // Caps per-message length.
        assert!(trimmed[0].content.chars().count() <= 41);
    }

    #[test]
    fn code_requests_route_to_code_intent() {
        let plan = heuristic_plan("car controller script banao with drift");
        assert_eq!(plan.intent, "code");
    }

    #[test]
    fn app_noun_requests_route_to_code_not_the_image_pipeline() {
        // The reported bug: "make an calculator" fell through to the image
        // pipeline (wants_create with no code keyword). App/tool nouns must
        // build the actual program.
        for text in [
            "make an calculator",
            "calculator banao",
            "make a snake game",
            "todo app banao",
            "build a clock",
        ] {
            let plan = heuristic_plan(text);
            assert_eq!(plan.intent, "code", "{text:?} must route to code");
        }
    }

    #[test]
    fn reverse_engineering_requests_route_to_code_for_the_rea_workflow() {
        // REA integration: "understand this app" tasks belong to the code
        // agent (which drives the `rea` CLI), never to chat or a media job.
        for text in [
            "reverse engineer this app and rebuild the feature",
            "is binary ko decompile karke samjhao",
            "disassemble the main executable",
        ] {
            let plan = heuristic_plan(text);
            assert_eq!(plan.intent, "code", "{text:?} must route to code");
        }
    }

    #[test]
    fn any_kind_of_software_request_routes_to_code() {
        // Broadened platform vocabulary — "every type of application":
        // APIs, bots, game tooling, web backends, any language.
        for text in [
            "build a REST api",
            "develop a telegram bot",
            "make a launcher for minecraft",
            "php website banao",
            "make an android app",
            "build an ios weather app",
        ] {
            let plan = heuristic_plan(text);
            assert_eq!(plan.intent, "code", "{text:?} must route to code");
        }
    }

    #[test]
    fn arbitration_overrides_media_plans_for_unambiguous_app_requests() {
        // The regression behind the whole fix: a small local model classified
        // "make an calculator" as IMAGE and the app drew a picture instead of
        // building the calculator. Any model misreading now loses to the
        // deterministic arbiter.
        let media = parse_plan_json(
            r#"{"intent":"image","subject":"a glowing calculator concept art","quality":"standard","count":1,"summary":"Image"}"#,
        )
        .expect("media plan must parse");
        let fixed = arbitrate_plan(media, "make an calculator");
        assert_eq!(fixed.intent, "code");
        assert_eq!(fixed.subject, "calculator");
        assert!(fixed.steps.is_empty());

        let video = parse_plan_json(
            r#"{"intent":"video","subject":"todo app timelapse","quality":"standard","count":1,"summary":"Video"}"#,
        )
        .unwrap();
        assert_eq!(arbitrate_plan(video, "todo app banao").intent, "code");
    }

    #[test]
    fn arbitration_keeps_every_other_plan_untouched() {
        // Narrow on purpose: media requests and noisy words ("error") never
        // flip a plan, and code plans pass through unchanged.
        for (prompt, intent) in [
            ("concept art of a neon sports car", "image"),
            ("a low-poly sci-fi crate 3D model", "model3d"),
            ("make a poster showing an error dialog", "image"),
        ] {
            let media = parse_plan_json(&format!(
                r#"{{"intent":"{intent}","subject":"x","quality":"standard","count":1,"summary":"s"}}"#
            ))
            .unwrap();
            assert_eq!(
                arbitrate_plan(media, prompt).intent,
                intent,
                "{prompt:?} must stay {intent}"
            );
        }
        let code = parse_plan_json(
            r#"{"intent":"code","subject":"drift physics","quality":"high","count":1,"fileName":"CarController.cs","summary":"Write"}"#,
        )
        .unwrap();
        assert_eq!(
            arbitrate_plan(code, "write the drift physics car controller script").intent,
            "code"
        );
    }

    #[test]
    fn short_app_nouns_match_whole_words_only() {
        // "apple" must not match the "app" noun; "app" must.
        let pie = heuristic_plan("make an apple pie recipe image");
        assert_ne!(pie.intent, "code");
        let app = heuristic_plan("make an app for notes");
        assert_eq!(app.intent, "code");
    }

    #[test]
    fn asset_prompts_with_game_words_stay_in_the_asset_pipeline() {
        let plan = heuristic_plan("make a game ready 3d game character");
        assert_eq!(plan.intent, "full_pipeline");
    }

    #[test]
    fn strip_fillers_removes_every_leading_article() {
        // Regression: the stale lowercase pass only stripped "make ", leaving
        // the broken subject "an calculator" visible in the UI.
        assert_eq!(strip_fillers("make an calculator"), "calculator");
        assert_eq!(strip_fillers("banao ek neon car"), "neon car");
    }

    #[test]
    fn bug_fix_requests_route_to_code_intent() {
        let plan = heuristic_plan("mera project error de raha hai, fix karo");
        assert_eq!(plan.intent, "code");
        let plan = heuristic_plan("fix the bug in my flutter app");
        assert_eq!(plan.intent, "code");
    }

    #[test]
    fn questions_about_errors_stay_chat() {
        let plan = heuristic_plan("what does this error mean?");
        assert_eq!(plan.intent, "chat");
    }

    #[test]
    fn parse_plan_json_reads_file_name() {
        let plan = parse_plan_json(
            r#"{"intent":"code","subject":"drift car controller","quality":"high","count":1,"fileName":"CarController.cs","summary":"Write script"}"#,
        )
        .expect("valid code plan must parse");
        assert_eq!(plan.intent, "code");
        assert_eq!(plan.file_name.as_deref(), Some("CarController.cs"));
    }

    #[test]
    fn parse_plan_json_reads_custom_steps() {
        let plan = parse_plan_json(
            r#"{"intent":"asset_pack","subject":"rugged sci-fi crate","quality":"high","count":1,"steps":["image","video","model3d"],"summary":"Full pack"}"#,
        )
        .expect("valid asset_pack plan must parse");
        assert_eq!(
            plan.steps,
            vec![
                "image".to_string(),
                "video".to_string(),
                "model3d".to_string()
            ]
        );
    }

    #[test]
    fn json_parsing_accepts_valid_plan() {
        let plan = parse_plan_json(
            r#"```json
            {"intent":"image","subject":"neon sports car","negativePrompt":"blurry","quality":"high","count":2,"summary":"Two images"}
            ```"#,
        )
        .unwrap();
        assert_eq!(plan.intent, "image");
        assert_eq!(plan.count, 2);
        assert_eq!(plan.quality, "high");
        assert_eq!(plan.source, "llm");
    }

    #[test]
    fn json_parsing_rejects_bad_intent_and_missing_subject() {
        assert!(parse_plan_json(r#"{"intent":"fly","subject":"x"}"#).is_none());
        assert!(parse_plan_json(r#"{"intent":"image"}"#).is_none());
        assert!(parse_plan_json("not json at all").is_none());
    }

    #[test]
    fn count_is_clamped() {
        let plan = parse_plan_json(r#"{"intent":"image","subject":"x","count":99}"#).unwrap();
        assert_eq!(plan.count, 4);
    }

    /// Single-provider config pointing at a scripted loopback endpoint
    /// (auto-switch off so `interpret` makes exactly one LLM call per prompt).
    fn scripted_config(base_url: String) -> llm::LlmConfig {
        let mut providers = std::collections::HashMap::new();
        providers.insert(
            llm::LlmProvider::Custom,
            llm::LlmProviderConfig {
                provider: llm::LlmProvider::Custom,
                api_key: None,
                model: "mock-planner".into(),
                enabled: true,
                base_url: Some(base_url),
            },
        );
        llm::LlmConfig {
            active_provider: llm::LlmProvider::Custom,
            providers,
            auto_switch_on_quota_hit: false,
        }
    }

    /// End-to-end smoke harness for the Studio chat intent planner: real
    /// `interpret` → `llm_plan` → HTTP POST to a scripted OpenAI-compatible
    /// endpoint → `parse_plan_json`. One canned planner reply per prompt, in
    /// order. Also asserts the wire actually carried the planner system
    /// prompt and each user prompt, so a passing run cannot be a silent
    /// heuristic fallback.
    fn scripted_planner(replies: &[&str], prompts: &[&str]) -> Vec<AgentPlan> {
        let responses: Vec<Vec<u8>> = replies
            .iter()
            .map(|reply| {
                test_support::json_response(
                    200,
                    "OK",
                    &serde_json::json!({
                        "model": "mock-planner",
                        "choices": [{
                            "message": {"role": "assistant", "content": reply},
                            "finish_reason": "stop"
                        }]
                    })
                    .to_string(),
                )
            })
            .collect();
        let server = test_support::MockHttpServer::serve(responses);
        let config = scripted_config(format!("{}/v1", server.base_url()));
        let plans: Vec<AgentPlan> = prompts
            .iter()
            .map(|prompt| tauri::async_runtime::block_on(interpret(&config, prompt, &[])))
            .collect();
        let requests = server.requests();
        assert_eq!(requests.len(), prompts.len(), "one LLM call per prompt");
        for (request, prompt) in requests.iter().zip(prompts.iter()) {
            let body = request.body_string();
            assert!(
                body.contains(prompt),
                "request must carry the prompt: {body}"
            );
            assert!(
                body.contains("Nexora Studio agent"),
                "request must carry the planner system prompt"
            );
        }
        plans
    }

    /// End-to-end smoke: the four Studio chat plan families — image, video,
    /// 3D and code — through the full LLM planning path.
    #[test]
    fn smoke_interpret_plans_image_video_3d_and_code_via_llm() {
        let plans = scripted_planner(
            &[
                r#"{"intent":"image","subject":"neon sports car concept art","negativePrompt":"blurry","quality":"high","count":2,"summary":"Two concept images"}"#,
                r#"{"intent":"video","subject":"racing car on a neon highway, cinematic","quality":"standard","count":1,"summary":"A video clip"}"#,
                r#"{"intent":"model3d","subject":"low-poly sci-fi crate","negativePrompt":"","quality":"high","count":1,"summary":"A 3D model"}"#,
                r#"{"intent":"code","subject":"drift physics for the car controller","quality":"high","count":1,"fileName":"CarController.cs","summary":"Write the controller"}"#,
            ],
            &[
                "concept art of a neon sports car",
                "a short video of a racing car on a neon highway",
                "a low-poly sci-fi crate 3D model",
                "write the drift physics car controller script",
            ],
        );
        let intents: Vec<&str> = plans.iter().map(|plan| plan.intent.as_str()).collect();
        assert_eq!(intents, ["image", "video", "model3d", "code"]);
        for plan in &plans {
            assert_eq!(plan.source, "llm", "plans must come from the LLM path");
            assert_eq!(plan.plan_model.as_deref(), Some("mock-planner"));
            assert!(plan.plan_provider.is_some());
            assert!(!plan.plan_is_fallback);
        }
        assert_eq!(plans[0].count, 2);
        assert_eq!(plans[0].quality, "high");
        assert_eq!(plans[0].subject, "neon sports car concept art");
        assert_eq!(plans[2].negative_prompt, None);
        assert_eq!(plans[3].file_name.as_deref(), Some("CarController.cs"));
    }

    /// Chain smoke: the two composite plan families over the LLM path —
    /// full_pipeline (fixed concept → 3D → optimize chain in the executor,
    /// so the plan carries no explicit steps) and asset_pack (the explicit
    /// autonomous `steps` chain: preserved from the LLM reply with
    /// out-of-vocabulary steps dropped, defaulted to image → model3d when
    /// the reply omits it).
    #[test]
    fn smoke_interpret_plans_full_pipeline_and_asset_pack_chains_via_llm() {
        let plans = scripted_planner(
            &[
                r#"{"intent":"full_pipeline","subject":"armored sci-fi buggy","negativePrompt":"blurry","quality":"high","count":1,"steps":[],"summary":"Full pipeline for the buggy"}"#,
                r#"{"intent":"asset_pack","subject":"rugged sci-fi crate","quality":"high","count":1,"steps":["image","video","model3d","noise"],"summary":"Full pack"}"#,
                r#"{"intent":"asset_pack","subject":"neon street lamp","quality":"draft","count":1,"steps":[],"summary":"Minimal pack"}"#,
            ],
            &[
                "make a game-ready armored sci-fi buggy",
                "complete asset pack for a rugged sci-fi crate with a video",
                "quick asset pack for a neon street lamp",
            ],
        );
        let intents: Vec<&str> = plans.iter().map(|plan| plan.intent.as_str()).collect();
        assert_eq!(intents, ["full_pipeline", "asset_pack", "asset_pack"]);
        for plan in &plans {
            assert_eq!(plan.source, "llm", "plans must come from the LLM path");
            assert_eq!(plan.plan_model.as_deref(), Some("mock-planner"));
            assert!(plan.plan_provider.is_some());
            assert!(!plan.plan_is_fallback);
        }
        // full_pipeline: its chain is fixed in the executor, so the plan
        // stays chain-free and keeps the LLM's request fields.
        assert!(plans[0].steps.is_empty());
        assert_eq!(plans[0].quality, "high");
        assert_eq!(plans[0].subject, "armored sci-fi buggy");
        assert_eq!(plans[0].negative_prompt.as_deref(), Some("blurry"));
        // asset_pack: the LLM's chain survives the LLM path in order, with
        // anything outside the step vocabulary dropped.
        assert_eq!(plans[1].steps, ["image", "video", "model3d"]);
        assert_eq!(plans[1].summary, "Full pack");
        // asset_pack without a chain falls back to the default one.
        assert_eq!(plans[2].steps, ["image", "model3d"]);
        assert_eq!(plans[2].quality, "draft");
        assert_eq!(plans[2].count, 1);
    }

    /// A provider that accepts the request and then says nothing used to cost
    /// the full 180 s HTTP timeout per provider leg — which is how one simple
    /// message froze the chat for minutes. Classification now has its own
    /// budget and falls back to the built-in understanding inside it.
    #[test]
    fn a_silent_provider_cannot_stall_intent_classification() {
        let reply = test_support::json_response(
            200,
            "OK",
            &serde_json::json!({
                "model": "mock-planner",
                "choices": [{
                    "message": {"role": "assistant", "content": r#"{"intent":"image","subject":"car"}"#},
                    "finish_reason": "stop"
                }]
            })
            .to_string(),
        );
        // The handler sleeps far past the (test-sized) attempt budget before
        // answering, so only the budget can end the wait.
        let server = test_support::MockHttpServer::serve_with(1, move |_index, _request| {
            std::thread::sleep(Duration::from_millis(1_500));
            reply.clone()
        });
        let config = scripted_config(format!("{}/v1", server.base_url()));
        let started = Instant::now();
        let plan = tauri::async_runtime::block_on(interpret(
            &config,
            "make a 3d car asset for my game, AAA quality",
            &[],
        ));
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(2),
            "waited {elapsed:?} on a silent provider"
        );
        assert!(
            elapsed >= plan_attempt_budget(),
            "the attempt should use its budget before giving up: {elapsed:?}"
        );
        assert_eq!(
            plan.source, "heuristic",
            "a silent model must not block the plan"
        );
        assert!(plan.plan_provider.is_none());
        assert_eq!(plan.intent, "full_pipeline");
        // The request really did reach the provider — the timeout, not a
        // connection error, is what ended the wait.
        assert_eq!(server.requests().len(), 1);
    }

    /// The other half of the interpret contract: with every provider
    /// unreachable it must still return a plan (heuristic), never fail.
    #[test]
    fn smoke_interpret_falls_back_to_heuristic_when_the_llm_is_unreachable() {
        // Zero scripted exchanges: the ephemeral port closes immediately, so
        // the connection is refused and the LLM path fails fast.
        let server = test_support::MockHttpServer::serve(vec![]);
        let config = scripted_config(format!("{}/v1", server.base_url()));
        let plan = tauri::async_runtime::block_on(interpret(
            &config,
            "make a 3d car asset for my game, AAA quality",
            &[],
        ));
        assert_eq!(plan.source, "heuristic");
        assert_eq!(plan.intent, "full_pipeline");
        assert!(plan.plan_provider.is_none());
        server.join();
    }
}
