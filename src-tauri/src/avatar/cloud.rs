//! Own cloud GPU for the live avatar: not part of the Community Edition.
//!
//! JBWhisper Pro can start and stop a rented GPU for the avatar worker. The
//! Community Edition runs the avatar only on the person's own free Kaggle
//! notebook (see `kaggle.rs`), so this module keeps the same three entry points
//! and does nothing: there is never a cloud instance to start or stop.

use tauri::AppHandle;

use crate::config::AvatarConfig;

/// Always `false`: the Community Edition has no own cloud GPU mode.
pub fn cloud_mode(_settings: &AvatarConfig) -> bool {
    false
}

/// Nothing to start.
pub fn ensure_started(_app: &AppHandle) {}

/// Nothing to stop.
pub async fn stop(_settings: &AvatarConfig) {}
