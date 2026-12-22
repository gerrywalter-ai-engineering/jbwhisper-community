//! JBWhisper Community Edition: what this open-source build may do.
//!
//! The Community Edition runs without a JobBlynt account. There is no sign-in,
//! no billing and no gateway: every model call goes straight to OpenAI or
//! OpenRouter with the person's own key, kept in Windows Credential Manager.
//!
//! What it includes:
//!
//! * **Interview Practice**, answered either by you on the microphone or by
//!   Agent 02 (GPT-Live 1.2, which needs an OpenAI key);
//! * **Practice video** ("show and ask": camera, window, screen or the
//!   whiteboard), only with the person's own OpenAI key (see [`live_video`]);
//! * **Agent 02 with live avatar**, once the person has saved their own Kaggle
//!   API token: the avatar worker runs on their free Kaggle GPU.
//!
//! What it leaves to JBWhisper Pro (the Essentials plan on JobBlynt), shown
//! greyed out in the app:
//!
//! * Training and the GPT-Live interviewer,
//! * Restricted Live and Verified AI Live interviews,
//! * Phone Connection,
//! * the own cloud GPU for the avatar, its enhancement and its system camera,
//! * answer voices other than Neutral,
//! * the Second Brain (your vault) and local model runtimes.
//!
//! The locks are expressed as a local entitlement snapshot in the same shape
//! the JobBlynt server sends, so every existing check in Rust and every lock in
//! the UI applies unchanged. The commands that start a Pro feature also refuse
//! it in their own bodies (see `ipc.rs`), so hiding a button is never the
//! boundary.

use serde::Serialize;
use serde_json::{json, Value};

use crate::error::{AppError, Result};
use crate::secrets::vault;

/// This build is the Community Edition.
pub const COMMUNITY: bool = true;

/// Where people go to get JBWhisper Pro (the Essentials plan on JobBlynt).
pub const PRO_URL: &str = "https://jobblynt.com/jobblynt/jbwhisper/";

/// The plans page on JobBlynt, with Essentials preselected.
pub const PLANS_URL: &str = "https://jobblynt.com/jobblynt/?route=plans&plan=essentials";

/// The refusal code for a feature that comes with Pro.
pub const DENY_CODE: &str = "DENY_COMMUNITY";

/// The words for that refusal.
pub const DENY_MESSAGE: &str =
    "That comes with JBWhisper Pro. Switch to the Essentials plan on JobBlynt (jobblynt.com/jobblynt/jbwhisper/) to use it.";

/// The permission that unlocks the live avatar, given only with a Kaggle token.
pub const AVATAR_PERMISSION: &str = "avatar.kaggle";

/// Credential Manager entry for the person's Kaggle API token.
fn kaggle_target() -> String {
    vault::namespaced("community/kaggle")
}

/// What the Community Edition allows. Everything else is a Pro feature.
const ALLOWED: &[&str] = &[
    "app.access",
    "api_key.manage",
    "interview.live",
    "interview.history",
    "interview.ai_assistant",
    "interview.compliance",
];

/// What the app shows greyed out, with the way to Pro.
const PRO_ONLY: &[&str] = &[
    "training.use",
    "training.history",
    "phone.connect",
    "phone.diagnostics",
    "ai.hosted",
    "avatar.cloud",
    "avatar.enhance",
    "avatar.camera",
    "voice.styles",
    "second_brain.use",
    "second_brain.manage",
    "models.local",
];

/// OpenAI's pricing page, linked from the video cost hint.
pub const OPENAI_PRICING_URL: &str = "https://developers.openai.com/api/docs/pricing";

/// What the video controls say while no OpenAI key is saved.
pub const VIDEO_NEEDS_KEY: &str = "Add your own OpenAI key to use video";

/// Whether GPT-Live may be shown video here.
///
/// The Community Edition has no gateway and no plan minutes: video runs only
/// in Practice, and only on the person's own OpenAI key (which OpenAI bills
/// them for directly). Training and the live interviews stay Pro, so every
/// other mode gets the Pro refusal. `Err` carries the sentence the window
/// shows verbatim.
pub fn live_video(
    mode: Option<crate::compliance::InterviewMode>,
    own_openai_key: bool,
) -> std::result::Result<(), &'static str> {
    if mode != Some(crate::compliance::InterviewMode::Practice) {
        return Err(DENY_MESSAGE);
    }
    if !own_openai_key {
        return Err(VIDEO_NEEDS_KEY);
    }
    Ok(())
}

/// The refusal for a Pro feature.
pub fn denied() -> AppError {
    AppError::Entitlement {
        code: DENY_CODE.to_owned(),
        message: DENY_MESSAGE.to_owned(),
    }
}

/// The person's Kaggle API token, if they saved one.
pub fn kaggle_token() -> Option<String> {
    vault::read_at(&kaggle_target())
        .ok()
        .flatten()
        .map(|token| token.trim().to_owned())
        .filter(|token| !token.is_empty())
}

/// Whether the live avatar is unlocked (a Kaggle token is saved).
pub fn kaggle_ready() -> bool {
    kaggle_token().is_some()
}

fn permission(allowed: bool) -> Value {
    json!({
        "allowed": allowed,
        "source": "PLAN",
        "reason": if allowed { Value::Null } else { Value::from(DENY_CODE) },
        "unlimited": allowed,
        "usage": [],
        "promotion": null,
        "expiresAt": null,
    })
}

/// The local entitlement snapshot, in the JobBlynt server's shape.
pub fn snapshot() -> Value {
    let mut permissions = serde_json::Map::new();
    for id in ALLOWED {
        permissions.insert((*id).to_owned(), permission(true));
    }
    for id in PRO_ONLY {
        permissions.insert((*id).to_owned(), permission(false));
    }
    let kaggle = kaggle_ready();
    permissions.insert(AVATAR_PERMISSION.to_owned(), {
        let mut entry = permission(kaggle);
        if !kaggle {
            entry["reason"] = Value::from("NEED_KAGGLE_TOKEN");
        }
        entry
    });
    json!({
        "realPlan": "community",
        "effectivePlan": "community",
        "planPaid": false,
        "source": "COMMUNITY",
        "promotions": [],
        "permissions": permissions,
        "locks": PRO_ONLY
            .iter()
            .map(|id| json!({ "permission": id, "reason": DENY_CODE, "recovery": ["upgrade"] }))
            .collect::<Vec<_>>(),
        "provider": { "hosted": false, "byok": true, "preferOwn": true, "mode": "byok" },
        "byok": { "openai": null, "openrouter": null },
        "warnSeconds": [],
        // A local snapshot never goes stale; it is rebuilt when the Kaggle token changes.
        "ttlSeconds": 315_360_000u64,
    })
}

/// What the Community screens show about this install.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommunityStatus {
    pub community: bool,
    pub pro_url: &'static str,
    pub kaggle_ready: bool,
    pub openai_key: bool,
    pub openrouter_key: bool,
}

/// The Community Edition's status: which keys are saved, whether the avatar is unlocked.
#[tauri::command]
pub async fn community_status(
    state: tauri::State<'_, crate::state::AppState>,
) -> Result<CommunityStatus> {
    use crate::config::Provider;
    Ok(CommunityStatus {
        community: COMMUNITY,
        pro_url: PRO_URL,
        kaggle_ready: kaggle_ready(),
        openai_key: state.secrets.is_configured(Provider::OpenAi),
        openrouter_key: state.secrets.is_configured(Provider::OpenRouter),
    })
}

/// Save the person's Kaggle API token in Windows Credential Manager. Unlocks the live avatar.
#[tauri::command]
pub async fn set_kaggle_token(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::state::AppState>,
    token: String,
) -> Result<CommunityStatus> {
    let token = token.trim();
    if token.is_empty() {
        return Err(AppError::validation("that Kaggle token is empty"));
    }
    if token.len() > 4096 || token.chars().any(char::is_whitespace) {
        return Err(AppError::validation(
            "that does not look like a Kaggle API token",
        ));
    }
    vault::store_at(&kaggle_target(), token)?;
    state.entitlements.refresh_local(Some(&app));
    tracing::info!(target: "community", "Kaggle token saved in the OS vault");
    community_status(state).await
}

/// Remove the saved Kaggle API token. Locks the live avatar again.
#[tauri::command]
pub async fn remove_kaggle_token(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::state::AppState>,
) -> Result<CommunityStatus> {
    let _ = vault::remove_at(&kaggle_target());
    state.entitlements.refresh_local(Some(&app));
    tracing::info!(target: "community", "Kaggle token removed from the OS vault");
    community_status(state).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pro_features_are_locked_and_practice_is_open() {
        let snap = snapshot();
        let allowed = |id: &str| {
            snap["permissions"][id]["allowed"]
                .as_bool()
                .unwrap_or(false)
        };
        for id in [
            "training.use",
            "training.history",
            "phone.connect",
            "avatar.cloud",
        ] {
            assert!(!allowed(id), "{id} is a Pro feature");
            assert_eq!(snap["permissions"][id]["reason"], DENY_CODE);
        }
        for id in [
            "app.access",
            "interview.live",
            "interview.ai_assistant",
            "api_key.manage",
        ] {
            assert!(allowed(id), "{id} is part of the Community Edition");
        }
        assert_eq!(snap["effectivePlan"], "community");
    }

    #[test]
    fn video_needs_practice_and_an_own_openai_key() {
        use crate::compliance::InterviewMode;
        assert_eq!(live_video(Some(InterviewMode::Practice), true), Ok(()));
        assert_eq!(
            live_video(Some(InterviewMode::Practice), false),
            Err(VIDEO_NEEDS_KEY)
        );
        for mode in [
            InterviewMode::Training,
            InterviewMode::VerifiedAiLive,
            InterviewMode::RestrictedLive,
        ] {
            assert_eq!(live_video(Some(mode), true), Err(DENY_MESSAGE), "{mode:?} is Pro");
        }
        assert_eq!(live_video(None, true), Err(DENY_MESSAGE));
    }
}
