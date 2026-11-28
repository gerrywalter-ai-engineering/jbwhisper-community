//! Global keyboard shortcuts.
//!
//! These are deliberately OS-level rather than window-level. During an
//! interview the focused window is the video call, the shared editor, or the
//! browser — never this application. A shortcut that only works when the
//! overlay has focus would work in exactly the situation nobody is in.
//!
//! Three actions, matching the three controls on the ticker, because a control
//! whose keyboard equivalent does something subtly different is worse than no
//! keyboard equivalent at all:
//!
//! * **Ctrl+Alt+C** — capture: start or stop listening.
//! * **Ctrl+Alt+U** — understanding: start or stop reading the conversation.
//! * **Ctrl+Alt+S** — look at the screen now.
//!
//! Registration failure is reported and survivable. A shortcut another
//! application already owns is a conflict to be told about, not a reason to
//! refuse to start: the buttons on the ticker do the same jobs.

use std::sync::{Mutex as StdMutex, OnceLock, PoisonError};

use tauri::{AppHandle, Emitter as _, Manager as _};
use tauri_plugin_global_shortcut::{
    Code, GlobalShortcutExt as _, Modifiers, Shortcut, ShortcutState,
};

use crate::state::AppState;

/// Emitted after a hotkey has done its work, so the overlays can re-read the
/// state they display rather than guessing at it.
pub const TRIGGERED_EVENT: &str = "hotkey://triggered";

/// What a shortcut does. Named rather than positional so the event payload and
/// the ticker's controls cannot drift apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    ToggleCapture,
    ToggleUnderstanding,
    CaptureScreen,
}

impl Action {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ToggleCapture => "toggle_capture",
            Self::ToggleUnderstanding => "toggle_understanding",
            Self::CaptureScreen => "capture_screen",
        }
    }

    /// The chords this action will answer to, best first.
    ///
    /// More than one, because a global chord is a machine-wide resource that
    /// somebody else may already own — Ctrl+Alt+S is taken by a screenshot
    /// utility on many machines, and losing the feature to that would be a poor
    /// trade. Each candidate is tried in turn and the first free one wins.
    ///
    /// Ctrl+Alt leads rather than Ctrl+Shift: the latter is browser devtools
    /// and half the editors somebody might have open behind this.
    fn candidates(self) -> Vec<Shortcut> {
        let base = Modifiers::CONTROL | Modifiers::ALT;
        let shifted = Modifiers::CONTROL | Modifiers::ALT | Modifiers::SHIFT;
        let (letter, function) = match self {
            Self::ToggleCapture => (Code::KeyC, Code::F9),
            Self::ToggleUnderstanding => (Code::KeyU, Code::F10),
            Self::CaptureScreen => (Code::KeyS, Code::F11),
        };
        vec![
            Shortcut::new(Some(base), letter),
            Shortcut::new(Some(shifted), letter),
            // Function keys last: harder to reach, but far less contended.
            Shortcut::new(Some(base), function),
            Shortcut::new(Some(shifted), function),
        ]
    }

    pub const ALL: [Self; 3] = [
        Self::ToggleCapture,
        Self::ToggleUnderstanding,
        Self::CaptureScreen,
    ];
}

/// Register every shortcut, reporting the ones that could not be taken.
///
/// Called from `setup`, so it must not panic and must not block: a conflicting
/// shortcut is somebody else's application already using that chord, which is
/// their right.
pub fn register(app: &AppHandle) {
    let mut bound = Vec::new();
    for action in Action::ALL {
        let mut chord = None;
        for candidate in action.candidates() {
            let handle = app.clone();
            let result =
                app.global_shortcut()
                    .on_shortcut(candidate, move |_app, _shortcut, event| {
                        // Fire on press. Without this the action would also run
                        // on release, doing everything twice.
                        if event.state() != ShortcutState::Pressed {
                            return;
                        }
                        let handle = handle.clone();
                        tauri::async_runtime::spawn(async move {
                            perform(&handle, action).await;
                        });
                    });
            if result.is_ok() {
                chord = Some(label(candidate));
                break;
            }
        }

        if let Some(chord) = chord {
            tracing::info!(
                target: "hotkeys",
                action = action.as_str(),
                %chord,
                "global shortcut registered"
            );
            bound.push((action, chord));
        } else {
            // Survivable by design: the ticker's buttons do the same jobs, and
            // they will show that no chord is available rather than advertise
            // one that does nothing.
            // In practice the commonest cause is a second copy of this
            // application still running and holding them, so the message says
            // so: the alternative is somebody hunting for a conflict that is
            // their own stale window.
            tracing::warn!(
                target: "hotkeys",
                action = action.as_str(),
                "no chord could be claimed — another application, or an earlier \
                 copy of this one still running, already owns every candidate"
            );
        }
    }
    *bindings().lock().unwrap_or_else(PoisonError::into_inner) = bound;
}

/// Which chord each action actually got, so the buttons can teach the shortcut
/// that really works rather than the one we hoped for.
fn bindings() -> &'static StdMutex<Vec<(Action, String)>> {
    static BINDINGS: OnceLock<StdMutex<Vec<(Action, String)>>> = OnceLock::new();
    BINDINGS.get_or_init(|| StdMutex::new(Vec::new()))
}

/// The registered chord for each action, for the UI.
pub fn registered() -> Vec<(&'static str, String)> {
    bindings()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .map(|(action, chord)| (action.as_str(), chord.clone()))
        .collect()
}

/// A chord written the way a keyboard is labelled.
fn label(shortcut: Shortcut) -> String {
    let mut parts = Vec::new();
    if shortcut.mods.contains(Modifiers::CONTROL) {
        parts.push("Ctrl".to_owned());
    }
    if shortcut.mods.contains(Modifiers::ALT) {
        parts.push("Alt".to_owned());
    }
    if shortcut.mods.contains(Modifiers::SHIFT) {
        parts.push("Shift".to_owned());
    }
    parts.push(
        format!("{:?}", shortcut.key)
            .trim_start_matches("Key")
            .to_owned(),
    );
    parts.join("+")
}

/// Run an action and tell the overlays what happened.
///
/// Every branch is a toggle read from live state rather than from a remembered
/// flag: the same actions are available from the main window and the ticker, so
/// a remembered one would be wrong as soon as somebody used a button.
pub async fn perform(app: &AppHandle, action: Action) {
    let state = app.state::<AppState>();
    let outcome = match action {
        Action::ToggleCapture => {
            if state.transcription.is_running().await {
                crate::ipc::stop_transcription(state.clone())
                    .await
                    .map(|()| false)
            } else {
                crate::ipc::start_transcription(app.clone(), state.clone())
                    .await
                    .map(|()| true)
            }
        }
        Action::ToggleUnderstanding => {
            if state.conversation.is_running().await {
                crate::ipc::stop_conversation(app.clone(), state.clone())
                    .await
                    .map(|()| false)
            } else {
                crate::ipc::start_conversation(app.clone(), state.clone())
                    .await
                    .map(|()| true)
            }
        }
        Action::CaptureScreen => crate::ipc::capture_screen_now(app.clone(), state.clone())
            .await
            .map(|_| true),
    };

    match outcome {
        Ok(active) => {
            tracing::info!(target: "hotkeys", action = action.as_str(), active, "hotkey performed");
            let _ = app.emit(
                TRIGGERED_EVENT,
                serde_json::json!({
                    "action": action.as_str(),
                    "active": active,
                    "error": Option::<String>::None,
                }),
            );
        }
        Err(error) => {
            // Shown rather than swallowed: a hotkey that silently did nothing
            // is indistinguishable from one that is not registered, and the
            // person is mid-interview either way.
            tracing::warn!(target: "hotkeys", action = action.as_str(), %error, "hotkey failed");
            let _ = app.emit(
                TRIGGERED_EVENT,
                serde_json::json!({
                    "action": action.as_str(),
                    "active": false,
                    "error": Some(error.to_string()),
                }),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_action_has_a_distinct_name() {
        let mut names: Vec<_> = Action::ALL.iter().map(|action| action.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), Action::ALL.len(), "two actions share a name");
    }

    #[test]
    fn no_two_actions_compete_for_the_same_chord() {
        // Including the fallbacks. Two actions whose second choices collide
        // would mean the loser silently gets no shortcut on exactly the
        // machines where the fallbacks matter.
        let mut seen = Vec::new();
        for action in Action::ALL {
            for candidate in action.candidates() {
                assert!(
                    !seen.contains(&candidate),
                    "{} reuses a chord another action already claims",
                    action.as_str()
                );
                seen.push(candidate);
            }
        }
    }

    #[test]
    fn each_action_has_somewhere_to_fall_back_to() {
        // Ctrl+Alt+S is owned by a screenshot utility on a great many
        // machines. One candidate per action would mean losing the feature to
        // whatever happened to be installed.
        for action in Action::ALL {
            assert!(
                action.candidates().len() >= 2,
                "{} has no fallback chord",
                action.as_str()
            );
        }
    }

    #[test]
    fn chords_are_written_the_way_a_keyboard_is_labelled() {
        assert_eq!(
            label(Shortcut::new(
                Some(Modifiers::CONTROL | Modifiers::ALT),
                Code::KeyS
            )),
            "Ctrl+Alt+S"
        );
        assert_eq!(
            label(Shortcut::new(
                Some(Modifiers::CONTROL | Modifiers::ALT | Modifiers::SHIFT),
                Code::F11
            )),
            "Ctrl+Alt+Shift+F11"
        );
    }
}
