//! Online-first, local-fallback model strategy — "jab internet ho to best
//! free online models, warna local setup".
//!
//! One pure planner answers, per task, the same question: what should the
//! app use right now, best option first? Online candidates are the free
//! tiers that actually exist (verified against provider docs 2026-10):
//!
//! - **coding** — free cloud code models (NVIDIA NIM `openai/gpt-oss-20b`,
//!   OpenRouter `:free` code models, free-tier Gemini), then the local
//!   Ollama coder.
//! - **image** — cloud Gemini image when a key is on file (the app's
//!   existing keyless-never path), else the local A1111/ComfyUI engines.
//!   Keyless free web image APIs exist (Pollinations, Cloudflare FLUX) but
//!   are not integrated yet — the reason line says so honestly.
//! - **video** — no dependable free hosted video API exists right now
//!   (provider docs checked), so the local ComfyUI/Wan chain stays primary
//!   even online.
//! - **model3d** — local Hunyuan3D first; hosted free tiers (Tripo 200
//!   credits/month) need an account + separate client, so they only get
//!   recommended when unlocked later.
//!
//! The planner is pure ([`plan`]) and unit-tested; `resolve_auto_plan` feeds
//! it live connectivity/config/engine facts.

use serde::{Deserialize, Serialize};

use crate::connectivity;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TaskKind {
    Coding,
    Image,
    Video,
    Model3d,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Online,
    Local,
}

/// What the device actually has available right now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Offers {
    pub online: bool,
    /// Any configured cloud LLM/image key (OpenRouter/NIM/Gemini/…).
    pub cloud_key: bool,
    /// A reachable local LLM runtime (Ollama / LM Studio / llama.cpp).
    pub local_llm: bool,
    pub local_image: bool,
    pub local_video: bool,
    pub local_3d: bool,
}

/// One candidate in the plan, best first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Choice {
    pub source: Source,
    pub provider_id: String,
    pub model: String,
    pub label: String,
    pub reason: String,
}

fn choice(source: Source, provider_id: &str, model: &str, label: &str, reason: &str) -> Choice {
    Choice {
        source,
        provider_id: provider_id.to_string(),
        model: model.to_string(),
        label: label.to_string(),
        reason: reason.to_string(),
    }
}

/// Ordered candidates for one task with the app's real provider ids. Online
/// legs appear only when the device is online AND their requirement (a cloud
/// key) is met; the local leg is appended whenever the engine exists.
pub fn plan(task: TaskKind, offers: &Offers) -> Vec<Choice> {
    let mut choices = Vec::new();
    match task {
        TaskKind::Coding => {
            if offers.online && offers.cloud_key {
                choices.push(choice(
                    Source::Online,
                    "cloud.free",
                    "openai/gpt-oss-20b",
                    "Free cloud code model (NVIDIA NIM)",
                    "online + cloud key — best free coding tier",
                ));
                choices.push(choice(
                    Source::Online,
                    "cloud.free",
                    "qwen/qwen3-coder:free",
                    "Free OpenRouter code model",
                    "free-tier fallback (:free catalog)",
                ));
            }
            if offers.local_llm {
                choices.push(choice(
                    Source::Local,
                    "local.ollama",
                    "qwen2.5-coder:7b",
                    "Local Ollama coder",
                    if offers.online && offers.cloud_key {
                        "offline fallback — runs without internet"
                    } else {
                        "no usable free online tier right now — local setup"
                    },
                ));
            }
        }
        TaskKind::Image => {
            if offers.online && offers.cloud_key {
                choices.push(choice(
                    Source::Online,
                    "cloud.gemini",
                    "gemini-nano-banana-2.1",
                    "Cloud Gemini image",
                    "online + key — the app's cloud image path",
                ));
            }
            if offers.local_image {
                choices.push(choice(
                    Source::Local,
                    "local.a1111",
                    "stable-diffusion",
                    "Local Automatic1111 / ComfyUI",
                    if offers.online && offers.cloud_key {
                        "offline fallback"
                    } else {
                        "keyless free web image APIs are not integrated yet — local setup"
                    },
                ));
            }
        }
        TaskKind::Video => {
            // No dependable free hosted video API exists (docs checked
            // 2026-10) — local stays primary even when online.
            if offers.local_video {
                choices.push(choice(
                    Source::Local,
                    "local.comfyui",
                    "wan",
                    "Local ComfyUI (Wan)",
                    "no dependable free online video API — local setup is the best free option",
                ));
            }
        }
        TaskKind::Model3d => {
            if offers.local_3d {
                choices.push(choice(
                    Source::Local,
                    "local.hunyuan3d",
                    "hunyuan3d",
                    "Local Hunyuan3D",
                    "hosted 3D free tiers (e.g. Tripo) need an account + client — local setup",
                ));
            }
        }
    }
    choices
}

/// Best coding model from a discovered catalog list (the autopilot feed),
/// preferring code-specialist free models; `None` for an empty list.
pub fn best_coding_model(discovered: &[String]) -> Option<String> {
    let ranked = [
        "qwen3-coder",
        "qwen2.5-coder",
        "deepseek",
        "codellama",
        "starcoder",
        "glm",
    ];
    for needle in ranked {
        if let Some(model) = discovered
            .iter()
            .find(|model| model.to_ascii_lowercase().contains(needle))
        {
            return Some(model.clone());
        }
    }
    discovered.first().cloned()
}

// -----------------------------------------------------------------------
// Tauri command
// -----------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoPlan {
    pub task: String,
    pub online: bool,
    pub choices: Vec<Choice>,
    /// Best free coding model seen in the live model catalog (autopilot
    /// feed), when the catalog has one — the dynamic pick on top of the
    /// static plan above.
    pub best_free_coding_model: Option<String>,
}

/// What the app will use for this task right now, best option first —
/// online free tier when connected, local setup otherwise.
#[tauri::command]
pub async fn resolve_auto_plan(
    task: TaskKind,
    state: tauri::State<'_, crate::AppState>,
) -> Result<AutoPlan, String> {
    let online = connectivity::is_online().await;
    let llm = state.llm_config.lock().unwrap().clone();
    let cloud_key = llm.providers.values().any(|entry| {
        entry
            .api_key
            .as_deref()
            .map(|key| !key.trim().is_empty())
            .unwrap_or(false)
    });
    let local_llm = crate::code_agent::detect_local_runtimes()
        .await
        .iter()
        .any(|runtime| runtime.is_reachable);
    let local_image = state.image_provider_config.lock().unwrap().enabled;
    let offers = Offers {
        online,
        cloud_key,
        local_llm,
        local_image,
        local_video: true,
        local_3d: true,
    };
    let catalog = crate::autopilot::load_catalog(&crate::autopilot::catalog_path());
    // Endpoint-scoped: only what the configured Custom endpoint serves is a
    // valid pick here (an OpenRouter `:free` id is nonsense on NVIDIA NIM).
    let custom_base = crate::llm::custom_base_url(&llm);
    let discovered = crate::autopilot::discovered_for_custom(&catalog, custom_base.as_deref());
    Ok(AutoPlan {
        task: format!("{task:?}").to_ascii_lowercase(),
        online,
        choices: plan(task, &offers),
        best_free_coding_model: best_coding_model(&discovered),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offers(online: bool, cloud_key: bool, local: bool) -> Offers {
        Offers {
            online,
            cloud_key,
            local_llm: local,
            local_image: local,
            local_video: local,
            local_3d: local,
        }
    }

    #[test]
    fn online_with_a_key_prefers_the_free_cloud_tier_and_keeps_local_as_fallback() {
        let choices = plan(TaskKind::Coding, &offers(true, true, true));
        assert_eq!(choices[0].source, Source::Online);
        assert!(choices[0].reason.contains("best free"));
        assert_eq!(choices.last().unwrap().source, Source::Local);
        assert!(choices.last().unwrap().reason.contains("offline fallback"));
    }

    #[test]
    fn offline_goes_straight_to_the_local_setup() {
        for task in [TaskKind::Coding, TaskKind::Image] {
            let choices = plan(task, &offers(false, true, true));
            assert_eq!(choices.len(), 1, "{task:?}");
            assert_eq!(choices[0].source, Source::Local);
        }
    }

    #[test]
    fn online_without_a_key_stays_local_and_says_why() {
        let choices = plan(TaskKind::Image, &offers(true, false, true));
        assert_eq!(choices.len(), 1);
        assert_eq!(choices[0].source, Source::Local);
        assert!(
            choices[0].reason.contains("not integrated"),
            "{}",
            choices[0].reason
        );
    }

    #[test]
    fn no_local_engine_means_no_local_choice() {
        let choices = plan(TaskKind::Coding, &offers(false, false, false));
        assert!(choices.is_empty());
    }

    #[test]
    fn video_and_3d_are_local_first_because_no_free_hosted_api_qualifies() {
        let video = plan(TaskKind::Video, &offers(true, true, true));
        assert_eq!(video[0].source, Source::Local);
        assert!(
            video[0]
                .reason
                .contains("no dependable free online video API")
        );
        let model3d = plan(TaskKind::Model3d, &offers(true, true, true));
        assert_eq!(model3d[0].source, Source::Local);
        assert!(model3d[0].reason.contains("Tripo"));
    }

    #[test]
    fn best_coding_model_prefers_code_specialists() {
        let discovered = vec![
            "text-embedding-004".to_string(),
            "deepseek-r1:free".to_string(),
            "qwen3-coder:free".to_string(),
        ];
        assert_eq!(
            best_coding_model(&discovered).as_deref(),
            Some("qwen3-coder:free")
        );
        assert_eq!(best_coding_model(&[]), None);
    }
}
