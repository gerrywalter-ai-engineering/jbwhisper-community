//! Shared application state.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::SystemTime;

use serde::Serialize;
use tauri::AppHandle;
use tokio::sync::{Mutex, MutexGuard, OwnedMutexGuard, RwLock};

use crate::answer::{AnswerEngine, RunSupervisor, VisibleAnswerClock};
use crate::audio::AudioEngine;
use crate::auth::AuthSession;
use crate::benchmark::Benchmarks;
use crate::billing::Billing;
use crate::compliance::{ComplianceAuthority, ComplianceStore, InterviewAuthorization};
use crate::config::{AppConfig, VaultConfig};
use crate::conversation::ConversationEngine;
use crate::error::Result;
use crate::live::LiveManager;
use crate::llm::{LlmClient, ResponsesClient};
use crate::paths::AppPaths;
use crate::privacy::Inspector;
use crate::recording::Recorder;
use crate::retrieval::Speculation;
use crate::secrets::SecretStore;
use crate::session::{InterviewRepo, SessionStore};
use crate::stt::TranscriptionManager;
use crate::training::TrainingSession;
use crate::vault::VaultIndex;
use crate::vision::ScreenContextCache;
use crate::voice::VoiceStore;

#[derive(Debug, Clone, Serialize)]
pub struct BuildInfo {
    pub name: &'static str,
    pub version: &'static str,
    pub profile: &'static str,
    pub target_os: &'static str,
}

impl BuildInfo {
    pub const fn current() -> Self {
        Self {
            name: env!("CARGO_PKG_NAME"),
            version: env!("CARGO_PKG_VERSION"),
            profile: if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            },
            target_os: std::env::consts::OS,
        }
    }
}

#[derive(Debug)]
pub struct AppState {
    /// Whether the interview is paused.
    ///
    /// Paused is not stopped, and the difference is the point. The session
    /// keeps its compliance authorisation and its billing attachment, because
    /// somebody who pauses for a phone call is still in the same interview and
    /// making them re-declare what it may do would be absurd.
    ///
    /// What stops is everything that costs or reveals. Audio stops reaching the
    /// provider, so nothing is transcribed and nothing is sent anywhere; and
    /// understanding stops evaluating, so nothing is answered. Both are gates
    /// on the way out rather than teardowns, which is what lets resuming be
    /// instant instead of a reconnection.
    pub paused: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub paths: AppPaths,
    pub secrets: SecretStore,
    /// Who is signed in. An `Arc` because the browser sign-in runs as a task
    /// that outlives the IPC call which started it.
    pub auth: Arc<AuthSession>,
    /// What the account is entitled to, and the one clock that meters work.
    ///
    /// Inert unless `billing.base_url` is configured — see [`crate::billing`].
    pub billing: Billing,
    /// What the signed-in JobBlynt account may do, as the server decides it,
    /// and the metered sessions it is running. See `crate::entitlements`.
    pub entitlements: Arc<crate::entitlements::Entitlements>,
    pub build: BuildInfo,
    pub started_at: SystemTime,
    pub audio: AudioEngine,
    pub transcription: TranscriptionManager,
    /// Shared chat-completions client for every non-realtime model role.
    pub llm: LlmClient,
    /// Native OpenAI Responses WebSocket client for the experimental hosted
    /// Multi-agent path. It shares diagnostics and circuit state with `llm`.
    pub responses: ResponsesClient,
    /// Every outbound request, and exactly what local context it carried.
    ///
    /// One inspector shared by the chat client and the streaming answer engine:
    /// two lists would mean the answers — the requests that actually carry the
    /// notes — sat in a different place from everything else.
    pub inspector: Arc<Inspector>,
    pub conversation: ConversationEngine,
    /// Session-scoped changed frames and revision-bound vision readings.
    pub screen_context: ScreenContextCache,
    /// The local Obsidian index. The only route to a note.
    pub vault: VaultIndex,
    pub answer: AnswerEngine,
    /// GPT-Live: the full-duplex answer path and the training duplex. Idle
    /// unless GPT-Live is the chosen answer engine or training started it.
    pub live: LiveManager,
    /// Owns every question-scoped async task and its cancellation barrier.
    pub runs: RunSupervisor,
    /// Notes found while the question was still being asked.
    pub speculation: Speculation,
    /// When the current answer started, so the overlay can report the moment it
    /// became readable rather than the moment we produced it.
    pub visible_answer: VisibleAnswerClock,
    /// Local recording. Never leaves the machine.
    pub recorder: Recorder,
    /// Training Mode: capturing what the candidate said, rather than answering.
    ///
    /// Idle unless a training session has been started. While it is capturing,
    /// the answer path stands down — that is the whole of the mode switch, and
    /// it is read on the supervisor's hot path as a single atomic.
    pub training: TrainingSession,
    /// How the candidate speaks, learned from what they have actually said.
    ///
    /// Style only. Nothing here can widen what an answer may claim about the
    /// candidate; it decides wording, and the evidence sections decide truth.
    /// Kept beside `training` because that is where its samples come from, and
    /// deliberately not reachable from the answer engine's write side — the
    /// answer path reads this store and never writes to it, which is what
    /// stops generated text from training the voice that generates it.
    pub voice: VoiceStore,
    /// Stage latencies, measured on the live path rather than in a harness.
    ///
    /// Shared rather than owned outright: the voice store times its own profile
    /// rebuilds, which happen inside an admission and so cannot be timed from a
    /// call site.
    pub benchmarks: Arc<Benchmarks>,
    /// The interview log. `None` until a session is started.
    pub session: RwLock<Option<Arc<SessionStore>>>,
    /// The live workspace: every turn, answer version, note and switch of the
    /// interview, written to the session log before it is shown.
    pub interview: Arc<InterviewRepo>,
    /// The run the header's Clear removed, kept so Undo can put it back.
    pub cleared_run: std::sync::Mutex<Option<crate::ipc::ClearedRun>>,
    /// Set by Undo: the next run continues on the restored record.
    pub continue_restored: std::sync::atomic::AtomicBool,
    /// The one authority on whether a paid session is alive. See [crate::lifecycle].
    pub lifecycle: Arc<crate::lifecycle::Lifecycle>,
    /// Who may disable compliance enforcement, and where what they agreed to is
    /// kept. Independent of `auth` and `billing` on purpose: identity,
    /// entitlement and interview permission are three different questions, and
    /// answering one with another is the mistake this whole layer exists to
    /// correct.
    pub compliance: ComplianceAuthority,
    /// The LAN mirror. Inert until a person turns it on: no listener exists,
    /// no certificate is minted, and the fanout refuses every content frame
    /// because the gate has not been asked yet.
    pub bridge: Arc<crate::bridge::host::Bridge>,
    /// The LAN mirror. Inert until a person turns it on: no listener exists,
    /// no certificate is minted, and the fanout refuses every content frame
    /// because the gate has not been asked yet.
    /// What this session is authorised to do. `None` until a session starts,
    /// which is itself the answer for every restricted capability.
    compliance_session: RwLock<Option<InterviewAuthorization>>,
    config: RwLock<AppConfig>,
    /// Serializes the complete read/modify/validate/persist/publish transaction.
    /// Keeping this separate from the read lock lets hot-path readers proceed
    /// while a settings command performs lifecycle work before publication.
    config_mutation: Arc<Mutex<()>>,
    /// Serializes physical overlay geometry changes with the configuration
    /// authority they publish. Every display transaction takes this gate
    /// before `config_mutation`; native move callbacks therefore wait here
    /// instead of acquiring the locks in the opposite order.
    overlay_placement_mutation: Mutex<()>,
    /// Last physically observed geometry that completed an authoritative
    /// create/move transaction. This supplies rollback even before the first
    /// placement has ever been persisted to configuration.
    overlay_runtime_geometry: StdMutex<HashMap<String, OverlayRuntimeGeometry>>,
}

/// What a previous interview left in memory.
///
/// Counts only. The point is to let somebody decide whether they mind losing
/// it, not to show them the content again — and a summary that carried the text
/// would put the previous session's words into a new session's UI, which is the
/// thing being fixed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LeftoverRun {
    /// Committed transcript lines still in memory.
    pub transcript_lines: usize,
    /// How far the previous session's questions had got.
    pub answered_questions: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OverlayRuntimeGeometry {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl AppState {
    pub fn new(
        paths: AppPaths,
        config: AppConfig,
        secrets: SecretStore,
        vault: VaultIndex,
    ) -> Self {
        let inspector = Arc::new(Inspector::new());

        let auth = Arc::new(AuthSession::new(&config.auth));

        let llm = LlmClient::with_inspector(Arc::clone(&inspector));
        // Resolved before `paths` is moved into the struct below.
        let compliance_dir = paths.compliance_dir.clone();
        let voice_dir = paths.voice_dir.clone();
        let responses =
            ResponsesClient::with_shared(Arc::clone(&inspector), Arc::clone(llm.breakers()));
        // One recorder, shared: the voice store times its own rebuilds, and
        // two recorders would be two sets of numbers for one application.
        let benchmarks = Arc::new(Benchmarks::new());

        Self {
            // Interviews start running, not paused.
            paused: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            paths,
            secrets,
            auth,
            // Community Edition: no billing server to ask.
            billing: Billing::new(&if crate::edition::COMMUNITY {
                String::new()
            } else {
                config.billing.usable_base_url()
            }),
            entitlements: Arc::new(crate::entitlements::Entitlements::new(
                &config.auth.resolved().issuer,
            )),
            build: BuildInfo::current(),
            started_at: SystemTime::now(),
            audio: AudioEngine::new(),
            transcription: TranscriptionManager::new(),
            llm,
            responses,
            conversation: ConversationEngine::new(),
            screen_context: ScreenContextCache::new(),
            vault,
            answer: AnswerEngine::with_inspector(Arc::clone(&inspector)),
            live: LiveManager::new(),
            runs: RunSupervisor::new(),
            inspector,
            speculation: Speculation::new(),
            visible_answer: VisibleAnswerClock::new(),
            recorder: Recorder::new(),
            training: TrainingSession::new(),
            voice: VoiceStore::open(voice_dir).measured_by(Arc::clone(&benchmarks)),
            benchmarks,
            session: RwLock::new(None),
            cleared_run: std::sync::Mutex::new(None),
            continue_restored: std::sync::atomic::AtomicBool::new(false),
            lifecycle: Arc::new(crate::lifecycle::Lifecycle::new()),
            interview: Arc::new({
                // The person's standing choices, read once; changing them
                // later never needs a restart.
                let repo = InterviewRepo::new();
                repo.load_choices(
                    config.live.switches,
                    match config.live.answer_engine {
                        crate::config::AnswerEngineKind::GptLive => {
                            crate::session::workspace::Answerer::Agent02
                        }
                        crate::config::AnswerEngineKind::Classic => {
                            crate::session::workspace::Answerer::Classic
                        }
                    },
                );
                repo
            }),
            compliance: ComplianceAuthority::new(ComplianceStore::new(compliance_dir)),
            bridge: Arc::new(crate::bridge::host::Bridge::new(env!("CARGO_PKG_VERSION"))),
            compliance_session: RwLock::new(None),
            config: RwLock::new(config),
            config_mutation: Arc::new(Mutex::new(())),
            overlay_placement_mutation: Mutex::new(()),
            overlay_runtime_geometry: StdMutex::new(HashMap::new()),
        }
    }

    pub async fn config(&self) -> AppConfig {
        self.config.read().await.clone()
    }

    /// The authorisation the running session was started under.
    pub async fn compliance_session(&self) -> Option<InterviewAuthorization> {
        self.compliance_session.read().await.clone()
    }

    /// What a previous interview left behind.
    ///
    /// `None` when there is nothing: a fresh launch, or a session that was
    /// already reset. The UI asks before discarding, and this is what tells it
    /// whether there is anything to ask about.
    pub fn leftover_run(&self) -> Option<LeftoverRun> {
        let transcript = self.transcription.transcript();
        let lines = transcript.len();
        if lines == 0 {
            return None;
        }
        Some(LeftoverRun {
            transcript_lines: lines,
            answered_questions: self.conversation.latest().map_or(0, |reading| {
                usize::try_from(reading.question_revision).unwrap_or(usize::MAX)
            }),
        })
    }

    /// Discard everything a previous interview recorded.
    ///
    /// # Why this is not optional
    ///
    /// The transcript store outlived the session that filled it. Nothing ever
    /// cleared it, so a second interview began with the first one's words
    /// already in evidence — and the answer path reads exactly that, both as
    /// recent conversation and as session memory.
    ///
    /// That is a wrong answer waiting to happen, and it is also a compliance
    /// breach with no visible symptom: a Practice session's transcript is
    /// readable by the Restricted Live session that follows it, under
    /// permissions that never authorised any of it. Two sessions, two
    /// authorisations, one pool of evidence.
    ///
    /// So this runs on every start, in Rust, whatever the renderer did or did
    /// not ask. A session's material belongs to the session that recorded it.
    pub fn reset_previous_run(&self) -> Option<LeftoverRun> {
        let leftover = self.leftover_run();

        // The transcript first: it is the one that was leaking, and everything
        // below is derived from it.
        self.transcription.transcript().clear();
        // Notes found for a question nobody is going to ask again.
        self.speculation.discard();
        // A clock still timing an answer from the last interview.
        self.visible_answer.clear();

        leftover
    }

    /// Install the authorisation for a session that is starting, or clear it.
    ///
    /// Takes the app handle so it can re-ask the compliance gate for the phone
    /// mirror, and it does that here rather than at the call sites because the
    /// first version left it to them and they forgot.
    ///
    /// The result was a mirror that evaluated the gate once, when it was
    /// switched on, and never again: authorising a session afterwards changed
    /// nothing, and the phone kept reporting "this session has no interview
    /// authorisation" for the rest of the run. Nothing was wrong on the desktop
    /// screen, which is what made it hard to see.
    ///
    /// Anything that changes what a session may do belongs on this path, so a
    /// fourth caller cannot reintroduce the same bug by omission.
    pub(crate) async fn set_compliance_session(
        &self,
        app: &AppHandle,
        authorization: Option<InterviewAuthorization>,
    ) {
        *self.compliance_session.write().await = authorization;
        self.bridge.refresh_gate(app).await;
        // Video the new authorisation does not cover stops at once (a mode
        // change to Restricted Live, a session ended).
        crate::live::media::revoke_unallowed(app).await;
    }

    /// The Keycloak subject of whoever is signed in.
    ///
    /// `None` when signed out, which every per-user lookup treats as "no
    /// vault, no settings" rather than as a default — the signed-out state must
    /// not read the last person's notes.
    pub async fn current_subject(&self) -> Option<String> {
        self.auth.subject().await
    }

    /// The vault configuration for whoever is signed in.
    ///
    /// With the gate compiled out — a debug build running `SB_AUTH_DISABLED` —
    /// there is no subject to key on, so the machine-wide path is used as it
    /// was before vaults were personal. Release builds have no such path.
    pub async fn vault_config(&self) -> VaultConfig {
        if !self.auth.is_enabled() {
            return self.config.read().await.vault.clone();
        }
        let subject = self.current_subject().await;
        self.config.read().await.vault_for(subject.as_deref())
    }

    /// Validate, persist, then publish. A rejected configuration leaves the
    /// running one untouched.
    pub async fn replace_config(&self, next: AppConfig) -> Result<()> {
        let _mutation = self.config_mutation.lock().await;
        self.replace_config_locked(next).await
    }

    pub(crate) async fn lock_config_mutation(&self) -> MutexGuard<'_, ()> {
        self.config_mutation.lock().await
    }

    pub(crate) async fn lock_config_mutation_owned(&self) -> OwnedMutexGuard<()> {
        Arc::clone(&self.config_mutation).lock_owned().await
    }

    pub(crate) async fn lock_overlay_placement_mutation(&self) -> MutexGuard<'_, ()> {
        self.overlay_placement_mutation.lock().await
    }

    pub(crate) fn remember_overlay_runtime_geometry(
        &self,
        overlay: &str,
        geometry: OverlayRuntimeGeometry,
    ) {
        self.overlay_runtime_geometry
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(overlay.to_owned(), geometry);
    }

    pub(crate) fn overlay_runtime_geometry(&self, overlay: &str) -> Option<OverlayRuntimeGeometry> {
        self.overlay_runtime_geometry
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(overlay)
            .copied()
    }

    /// Publish a configuration while the caller owns `lock_config_mutation`.
    pub(crate) async fn replace_config_locked(&self, next: AppConfig) -> Result<()> {
        next.validate()?;
        next.save(&self.paths)?;
        *self.config.write().await = next;

        // The model that was failing may not even be configured any more, and
        // holding a breaker open against a model nobody asked for would keep a
        // working one off the table.
        self.llm.breakers().reset();
        Ok(())
    }

    /// Atomically update a portion of the configuration without allowing a
    /// concurrent read-clone-write command to restore an older value.
    pub async fn update_config(
        &self,
        change: impl FnOnce(&mut AppConfig) + Send,
    ) -> Result<AppConfig> {
        let _mutation = self.config_mutation.lock().await;
        let mut next = self.config.read().await.clone();
        change(&mut next);
        self.replace_config_locked(next).await?;
        Ok(self.config.read().await.clone())
    }

    /// Apply a configuration mutation while enforcing the screen cache's
    /// runtime authority barrier. A selected-display change is treated like a
    /// privacy downgrade: the old generation is invalidated, every capture and
    /// upload is awaited, and retained screen state is cleared before the new
    /// config becomes observable.
    pub async fn replace_config_with_runtime_barriers(
        &self,
        app: &AppHandle,
        next: AppConfig,
    ) -> Result<AppConfig> {
        let _mutation = self.config_mutation.lock().await;
        self.replace_config_with_runtime_barriers_locked(app, next)
            .await
    }

    /// Closure variant used by overlay moves, which can change the ticker's
    /// selected display outside the main settings command.
    pub async fn update_config_with_runtime_barriers(
        &self,
        app: &AppHandle,
        change: impl FnOnce(&mut AppConfig) + Send,
    ) -> Result<AppConfig> {
        let _mutation = self.config_mutation.lock().await;
        let mut next = self.config.read().await.clone();
        change(&mut next);
        self.replace_config_with_runtime_barriers_locked(app, next)
            .await
    }

    /// Apply a fully prepared configuration while the caller owns
    /// `lock_config_mutation`. Overlay transactions use this entry point so
    /// their authoritative snapshot cannot be invalidated between deciding
    /// where a window belongs, moving it, and publishing that decision.
    pub(crate) async fn replace_config_with_runtime_barriers_locked(
        &self,
        app: &AppHandle,
        next: AppConfig,
    ) -> Result<AppConfig> {
        let current = self.config.read().await.clone();
        let conversation_running = self.conversation.is_running().await;
        let requires_screen_barrier = screen_authority_changed(&current, &next);
        let current_recording_screen = recording_screen_authority(&current);
        let next_recording_screen = recording_screen_authority(&next);

        if requires_screen_barrier {
            self.screen_context.stop().await;
        }
        // Effective recording-screen authority has two inputs. Disable and
        // drain before persistence so neither a privacy downgrade nor toggling
        // record_screen off can leave a capture running under denied config.
        // A false->true transition is deliberately deferred until after the
        // new authority is durable and published below.
        if !next_recording_screen {
            self.recorder.set_screen_capture_enabled(false).await?;
        }
        if let Err(error) = self.replace_config_locked(next).await {
            // Persistence failure leaves the old configuration authoritative.
            // Restore its worker after the temporary barrier.
            if current_recording_screen {
                if let Err(restore_error) = self.recorder.set_screen_capture_enabled(true).await {
                    return Err(crate::error::AppError::internal(format!(
                        "{error}; could not restore previous recording-screen runtime: {restore_error}"
                    )));
                }
            }
            if requires_screen_barrier && conversation_running {
                if let Err(restore_error) = self.screen_context.start(app).await {
                    return Err(crate::error::AppError::internal(format!(
                        "{error}; could not restore previous screen runtime: {restore_error}"
                    )));
                }
            }
            return Err(error);
        }
        if conversation_running {
            if let Err(start_error) = self.screen_context.start(app).await {
                // Publishing the new authority is not success until its
                // runtime has restarted. Restore both the in-memory and
                // persisted old configuration before bringing the old worker
                // back. The direct write keeps old authority even if the
                // recovery save itself encounters an I/O failure.
                self.screen_context.stop().await;
                let recording_restore = self
                    .recorder
                    .set_screen_capture_enabled(current_recording_screen)
                    .await;
                *self.config.write().await = current.clone();
                let restore_save = current.save(&self.paths);
                let restore_start = self.screen_context.start(app).await;
                let mut message = format!(
                    "could not restart screen runtime for updated configuration: {start_error}"
                );
                if let Err(error) = restore_save {
                    let _ = write!(
                        message,
                        "; could not restore persisted configuration: {error}"
                    );
                }
                if let Err(error) = restore_start {
                    let _ = write!(
                        message,
                        "; could not restore previous screen runtime: {error}"
                    );
                }
                if let Err(error) = recording_restore {
                    let _ = write!(
                        message,
                        "; could not restore previous recording-screen runtime: {error}"
                    );
                }
                return Err(crate::error::AppError::internal(message));
            }
        }
        if next_recording_screen && !current_recording_screen {
            if let Err(start_error) = self.recorder.set_screen_capture_enabled(true).await {
                // Enabling a writer is part of the transaction, not best
                // effort. Restore old durable/in-memory authority and both
                // runtimes while config authority is still held.
                self.screen_context.stop().await;
                let _ = self.recorder.set_screen_capture_enabled(false).await;
                *self.config.write().await = current.clone();
                let restore_save = current.save(&self.paths);
                let restore_start = if conversation_running {
                    self.screen_context.start(app).await.map(|_| ())
                } else {
                    Ok(())
                };
                let mut message = format!(
                    "could not start recording-screen runtime for updated configuration: {start_error}"
                );
                if let Err(error) = restore_save {
                    let _ = write!(
                        message,
                        "; could not restore persisted configuration: {error}"
                    );
                }
                if let Err(error) = restore_start {
                    let _ = write!(
                        message,
                        "; could not restore previous screen runtime: {error}"
                    );
                }
                return Err(crate::error::AppError::internal(message));
            }
        }
        Ok(self.config.read().await.clone())
    }

    /// Read a value out of the configuration without cloning the whole tree.
    pub async fn with_config<T: Send>(&self, read: impl FnOnce(&AppConfig) -> T + Send) -> T {
        read(&*self.config.read().await)
    }
}

pub(crate) fn screen_authority_changed(current: &AppConfig, next: &AppConfig) -> bool {
    current.overlay.ticker.display != next.overlay.ticker.display
        || (current.features.vision && current.privacy.allow_screen_capture)
            != (next.features.vision && next.privacy.allow_screen_capture)
}

pub(crate) const fn recording_screen_authority(config: &AppConfig) -> bool {
    config.privacy.allow_screen_capture && config.recording.record_screen
}

#[cfg(test)]
// Opacity assertions compare against the exact literal that was just written
// into the configuration. These are round-trips, not computed values.
#[allow(clippy::float_cmp)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn concurrent_config_updates_preserve_privacy_changes() {
        let temp = tempfile::tempdir().expect("temp dir");
        let paths = AppPaths::rooted_at(temp.path());
        paths.ensure().expect("paths");
        let vault = VaultIndex::open(&paths).expect("vault");
        let state = AppState::new(
            paths,
            AppConfig::default(),
            SecretStore::from_pairs([]),
            vault,
        );

        let privacy = state.update_config(|config| {
            config.privacy.allow_screen_capture = false;
        });
        let audio = state.update_config(|config| {
            config.audio.capture_aux = true;
        });
        let (privacy, audio) = tokio::join!(privacy, audio);
        privacy.expect("privacy update");
        audio.expect("audio update");

        let current = state.config().await;
        assert!(!current.privacy.allow_screen_capture);
        assert!(current.audio.capture_aux);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn overlay_placement_transactions_are_serialized() {
        let temp = tempfile::tempdir().expect("temp dir");
        let paths = AppPaths::rooted_at(temp.path());
        paths.ensure().expect("paths");
        let vault = VaultIndex::open(&paths).expect("vault");
        let state = AppState::new(
            paths,
            AppConfig::default(),
            SecretStore::from_pairs([]),
            vault,
        );

        let first = state.lock_overlay_placement_mutation().await;
        assert!(tokio::time::timeout(
            std::time::Duration::from_millis(5),
            state.lock_overlay_placement_mutation()
        )
        .await
        .is_err());
        drop(first);
        let _second = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            state.lock_overlay_placement_mutation(),
        )
        .await
        .expect("the next display transaction should run after the first");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn set_display_and_rescue_authority_excludes_stale_config_writers() {
        let temp = tempfile::tempdir().expect("temp dir");
        let paths = AppPaths::rooted_at(temp.path());
        paths.ensure().expect("paths");
        let vault = VaultIndex::open(&paths).expect("vault");
        let state = Arc::new(AppState::new(
            paths,
            AppConfig::default(),
            SecretStore::from_pairs([]),
            vault,
        ));

        // Every overlay transaction takes locks in this order. A settings
        // writer cannot publish while the native decision is in flight.
        let placement = state.lock_overlay_placement_mutation().await;
        let config = state.lock_config_mutation().await;
        let writer_state = Arc::clone(&state);
        let writer = tokio::spawn(async move {
            writer_state
                .update_config(|next| next.overlay.answer.opacity = 0.5)
                .await
        });
        tokio::task::yield_now().await;
        assert!(!writer.is_finished());

        drop(config);
        drop(placement);
        writer.await.expect("writer task").expect("config update");
        assert_eq!(state.config().await.overlay.answer.opacity, 0.5);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn queued_drag_persistence_merges_after_full_config_transaction() {
        let temp = tempfile::tempdir().expect("temp dir");
        let paths = AppPaths::rooted_at(temp.path());
        paths.ensure().expect("paths");
        let vault = VaultIndex::open(&paths).expect("vault");
        let state = Arc::new(AppState::new(
            paths,
            AppConfig::default(),
            SecretStore::from_pairs([]),
            vault,
        ));

        // Queue a full settings replacement and then a drag callback behind
        // the shared overlay gate. The drag must clone after the full document
        // publishes, otherwise its stale clone would restore old privacy.
        let held = state.lock_overlay_placement_mutation().await;
        let full_state = Arc::clone(&state);
        let full = tokio::spawn(async move {
            let _overlay = full_state.lock_overlay_placement_mutation().await;
            let _config = full_state.lock_config_mutation().await;
            let mut next = full_state.config().await;
            next.privacy.allow_screen_capture = false;
            full_state.replace_config_locked(next).await
        });
        tokio::task::yield_now().await;
        let drag_state = Arc::clone(&state);
        let drag = tokio::spawn(async move {
            let _overlay = drag_state.lock_overlay_placement_mutation().await;
            let _config = drag_state.lock_config_mutation().await;
            let mut next = drag_state.config().await;
            next.overlay.ticker.remember(
                "display-2".into(),
                crate::config::Placement {
                    x: 100,
                    y: 40,
                    width: 900,
                    height: 96,
                },
            );
            drag_state.replace_config_locked(next).await
        });
        drop(held);
        full.await.expect("full task").expect("full config");
        drag.await.expect("drag task").expect("drag config");

        let current = state.config().await;
        assert!(!current.privacy.allow_screen_capture);
        assert_eq!(current.overlay.ticker.display.as_deref(), Some("display-2"));
        assert_eq!(
            current
                .overlay
                .ticker
                .placement("display-2")
                .expect("placement")
                .x,
            100
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn queued_overlay_properties_merge_after_full_config_transaction() {
        let temp = tempfile::tempdir().expect("temp dir");
        let paths = AppPaths::rooted_at(temp.path());
        paths.ensure().expect("paths");
        let vault = VaultIndex::open(&paths).expect("vault");
        let state = Arc::new(AppState::new(
            paths,
            AppConfig::default(),
            SecretStore::from_pairs([]),
            vault,
        ));

        // Queue the full-document writer first. Tokio's mutex is FIFO, so
        // every focused writer below must snapshot the full document only
        // after it publishes, then merge just its own property.
        let held = state.lock_overlay_placement_mutation().await;
        let full_state = Arc::clone(&state);
        let full = tokio::spawn(async move {
            let _overlay = full_state.lock_overlay_placement_mutation().await;
            let _config = full_state.lock_config_mutation().await;
            let mut next = full_state.config().await;
            next.privacy.allow_screen_capture = false;
            next.audio.capture_aux = true;
            full_state.replace_config_locked(next).await
        });
        tokio::task::yield_now().await;

        let visible_state = Arc::clone(&state);
        let visible = tokio::spawn(async move {
            let _overlay = visible_state.lock_overlay_placement_mutation().await;
            let _config = visible_state.lock_config_mutation().await;
            let mut next = visible_state.config().await;
            next.overlay.answer.visible = true;
            visible_state.replace_config_locked(next).await
        });
        let locked_state = Arc::clone(&state);
        let locked = tokio::spawn(async move {
            let _overlay = locked_state.lock_overlay_placement_mutation().await;
            let _config = locked_state.lock_config_mutation().await;
            let mut next = locked_state.config().await;
            next.overlay.answer.locked = true;
            locked_state.replace_config_locked(next).await
        });
        let opacity_state = Arc::clone(&state);
        let opacity = tokio::spawn(async move {
            let _overlay = opacity_state.lock_overlay_placement_mutation().await;
            let _config = opacity_state.lock_config_mutation().await;
            let mut next = opacity_state.config().await;
            next.overlay.answer.opacity = 0.55;
            opacity_state.replace_config_locked(next).await
        });
        let blur_state = Arc::clone(&state);
        let blur = tokio::spawn(async move {
            let _overlay = blur_state.lock_overlay_placement_mutation().await;
            let _config = blur_state.lock_config_mutation().await;
            let mut next = blur_state.config().await;
            next.overlay.answer.blur = false;
            blur_state.replace_config_locked(next).await
        });

        drop(held);
        full.await.expect("full task").expect("full config");
        visible
            .await
            .expect("visible task")
            .expect("visible config");
        locked.await.expect("locked task").expect("locked config");
        opacity
            .await
            .expect("opacity task")
            .expect("opacity config");
        blur.await.expect("blur task").expect("blur config");

        let current = state.config().await;
        assert!(!current.privacy.allow_screen_capture);
        assert!(current.audio.capture_aux);
        assert!(current.overlay.answer.visible);
        assert!(current.overlay.answer.locked);
        assert_eq!(current.overlay.answer.opacity, 0.55);
        assert!(!current.overlay.answer.blur);
    }

    #[test]
    fn ticker_display_and_screen_permission_changes_require_a_barrier() {
        let current = AppConfig::default();
        let mut next = current.clone();
        next.overlay.ticker.display = Some("display-2".into());
        assert!(screen_authority_changed(&current, &next));

        let mut disabled = current.clone();
        disabled.privacy.allow_screen_capture = false;
        assert!(screen_authority_changed(&current, &disabled));

        let mut unrelated = current.clone();
        unrelated.overlay.answer.opacity = 0.5;
        assert!(!screen_authority_changed(&current, &unrelated));
    }

    #[test]
    fn recording_screen_authority_requires_both_privacy_and_request() {
        let mut config = AppConfig::default();
        assert!(!recording_screen_authority(&config));
        config.recording.record_screen = true;
        assert!(recording_screen_authority(&config));
        config.privacy.allow_screen_capture = false;
        assert!(!recording_screen_authority(&config));
    }

    #[test]
    fn recording_disable_precedes_save_and_enable_follows_publication() {
        let source = include_str!("state.rs");
        let transaction = source
            .split("pub(crate) async fn replace_config_with_runtime_barriers_locked")
            .nth(1)
            .expect("runtime transaction");
        let disable = transaction
            .find("if !next_recording_screen")
            .expect("pre-commit disable");
        let save = transaction
            .find("self.replace_config_locked(next)")
            .expect("config commit");
        let enable = transaction
            .find("if next_recording_screen && !current_recording_screen")
            .expect("post-commit enable");
        assert!(disable < save);
        assert!(save < enable);
    }
}

#[cfg(test)]
mod compliance_session_tests {
    /// Changing what a session may do must re-ask the phone mirror's gate.
    ///
    /// This was a real bug, and an invisible one: `refresh_gate` was called
    /// only when the mirror was switched on, so authorising a session
    /// afterwards never reached the fanout. The desktop looked correct
    /// throughout; the phone said "this session has no interview
    /// authorisation" for the rest of the run.
    ///
    /// Asserted against the source because the alternative needs a running
    /// Tauri application, and a guard that cannot run is worth less than a
    /// crude one that does.
    #[test]
    fn setting_the_session_refreshes_the_mirror_gate() {
        let source = include_str!("state.rs");
        let body = source
            .split_once("pub(crate) async fn set_compliance_session(")
            .expect("the setter")
            .1
            .split_once(
                "
    }",
            )
            .expect("its end")
            .0;

        assert!(
            body.contains("refresh_gate"),
            "set_compliance_session must re-ask the mirror's compliance gate"
        );
    }
}
