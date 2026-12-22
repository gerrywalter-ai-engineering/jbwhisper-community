//! SecondBrain AI Interviewer — application core.
//!
//! Everything that touches the disk, the microphone, the screen or an inference
//! provider lives on this side of the IPC boundary. The renderer draws, and asks.

pub mod answer;
pub mod audio;
pub mod auth;
pub mod avatar;
pub mod benchmark;
pub mod billing;
pub mod bridge;
pub mod compliance;
pub mod config;
pub mod context;
pub mod conversation;
pub mod edition;
pub mod entitlements;
pub mod error;
pub mod hotkeys;
pub mod ingest;
pub mod ipc;
pub mod language;
pub mod lifecycle;
pub mod live;
pub mod llm;
pub mod logging;
pub(crate) mod macros;
pub mod migrate;
pub mod paths;
pub mod privacy;
pub mod recording;
pub mod retrieval;
pub mod secrets;
pub mod selftest;
pub mod session;
pub mod speaker;
pub mod state;
pub mod stt;
#[cfg(any(test, feature = "test-audio"))]
pub mod test_audio;
pub mod tools;
pub mod training;
pub mod vault;
pub mod vision;
pub mod voice;
pub mod windows;

use std::sync::Arc;

use crate::config::AppConfig;
use crate::error::Result;
use crate::paths::AppPaths;
use crate::secrets::SecretStore;
use crate::state::AppState;
use tauri::{Listener as _, Manager as _};

/// Start the desktop application.
///
/// Startup is fail-fast: if the data directory cannot be created or the
/// configuration is malformed, the user gets a clear message instead of an app
/// that silently misbehaves halfway through an interview.
pub fn run() {
    // The hidden helper JBWhisper starts as it closes: it makes sure the
    // Kaggle avatar worker ends, and nothing else of the app starts.
    let args: Vec<String> = std::env::args().collect();
    if let Some(at) = args
        .iter()
        .position(|arg| arg == avatar::kaggle::STOP_HELPER_ARG)
    {
        let data_dir = args
            .get(at + 1)
            .map(std::path::PathBuf::from)
            .unwrap_or_default();
        std::process::exit(avatar::kaggle::stop_helper_main(&data_dir));
    }
    let (state, logging) = match bootstrap() {
        Ok(started) => started,
        Err(error) => {
            // Logging may not exist yet, so this goes straight to stderr.
            eprintln!("JBWhisper failed to start: {error}");
            std::process::exit(1);
        }
    };

    let app = tauri::Builder::default()
        // The picker only ever returns a path; reading whatever it points at
        // happens in Rust, behind the vault sandbox.
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .manage(state)
        // What the person showed this session (screens, pastes, files), kept
        // for follow-up questions. Session-scoped inside.
        .manage(vision::ask::AttachmentMemory::default())
        .invoke_handler(gated(tauri::generate_handler![
            bridge::commands::bridge_status,
            bridge::commands::set_bridge_enabled,
            bridge::commands::set_bridge_interface,
            bridge::commands::bridge_pairing_code,
            bridge::commands::clear_bridge_pairing_code,
            bridge::commands::bridge_devices,
            bridge::commands::revoke_bridge_device,
            bridge::commands::revoke_all_bridge_devices,
            bridge::commands::rotate_bridge_identity,
            ipc::app_info,
            ipc::get_config,
            ipc::set_config,
            ipc::credential_status,
            ipc::model_assignments,
            ipc::local_providers,
            ipc::local_provider_install_url,
            ipc::open_install_page,
            ipc::set_role_route,
            ipc::clear_role_route,
            ipc::set_quality_profile,
            ipc::health_check,
            ipc::list_displays,
            ipc::get_overlay_settings,
            ipc::minimise_main_window,
            ipc::set_overlay_visible,
            ipc::set_arrange_at_start,
            ipc::arrange_windows,
            ipc::set_overlay_locked,
            ipc::pin_overlay_top,
            ipc::set_overlay_opacity,
            ipc::set_overlay_blur,
            ipc::set_overlay_display,
            ipc::list_audio_devices,
            ipc::start_audio,
            ipc::stop_audio,
            ipc::audio_telemetry,
            ipc::set_audio_device,
            ipc::set_audio_source_enabled,
            ipc::start_transcription,
            ipc::stop_transcription,
            ipc::transcription_telemetry,
            ipc::recent_transcript,
            ipc::live_transcript,
            ipc::previous_run,
            ipc::reset_previous_run,
            ipc::start_conversation,
            ipc::stop_conversation,
            ipc::conversation_telemetry,
            ipc::conversation_state,
            ipc::screen_context_stats,
            ipc::capture_screen_now,
            ipc::ask_with_attachment,
            ipc::manual_screen_active,
            ipc::clear_manual_screen,
            ipc::hotkey_bindings,
            ipc::vault_status,
            ipc::set_vault_path,
            ipc::rescan_vault,
            ipc::search_vault,
            ipc::set_question_source,
            ipc::set_answer_engine,
            ipc::get_interview_state,
            ipc::previous_training,
            ipc::interview_record,
            ipc::get_live_switches,
            ipc::set_live_switch,
            ipc::get_answerer,
            ipc::set_answerer,
            avatar::avatar_status,
            avatar::set_avatar_active,
            avatar::set_avatar_settings,
            avatar::set_avatar_simli_key,
            avatar::avatar_simli_session,
            avatar::avatar_photo,
            avatar::avatar_voice_remaining,
            avatar::avatar_camera_status,
            avatar::set_avatar_camera,
            avatar::avatar_camera_frame,
            avatar::kaggle::avatar_worker_status,
            avatar::kaggle::start_avatar_worker,
            avatar::kaggle::avatar_setup,
            avatar::kaggle::choose_avatar_video,
            avatar::close_avatar_window,
            avatar::set_avatar_enhance,
            avatar::set_avatar_own_voice,
            avatar::avatar_voice_samples,
            avatar::avatar_own_voice_ready,
            avatar::avatar_window_state,
            avatar::run_avatar_audio_test,
            avatar::avatar_own_voice_audio,
            ipc::explain_code,
            ipc::session_heartbeat,
            ipc::set_live_settings,
            ipc::live_telemetry,
            live::media::live_webrtc_offer,
            live::media::live_media_state,
            live::media::live_video_state,
            live::media::live_output_pcm,
            ipc::live_voices,
            ipc::start_live_duplex,
            ipc::stop_live_duplex,
            ipc::active_runs,
            ipc::stop_all_runs,
            ipc::announce_idle_run,
            ipc::snooze_idle_run,
            ipc::vault_notes,
            ipc::pending_embeddings,
            ipc::embed_notes,
            ipc::delete_vault_notes,
            ipc::tool_definitions,
            ipc::run_tool,
            ipc::answer_telemetry,
            ipc::speculation_stats,
            ipc::record_visible_answer,
            ipc::ingest_document,
            ipc::list_document_imports,
            ipc::ingest_session,
            ipc::session_summary,
            ipc::current_session,
            ipc::store_credential,
            ipc::remove_credential,
            ipc::credential_vault_available,
            ipc::auth_status,
            ipc::auth_sign_in,
            ipc::auth_sign_up,
            ipc::auth_cancel,
            ipc::auth_sign_out,
            ipc::billing_status,
            ipc::billing_refresh,
            ipc::billing_activate_device,
            ipc::billing_open_checkout,
            ipc::billing_checkout_state,
            ipc::billing_open_portal,
            ipc::billing_reopen_checkout,
            ipc::billing_cancel_checkout,
            ipc::auth_retry,
            ipc::compliance_status,
            ipc::current_compliance_contract,
            ipc::accept_compliance_override,
            ipc::admin_accept_compliance_override,
            ipc::revoke_compliance_override,
            ipc::set_compliance_mode,
            ipc::create_interview_authorization,
            ipc::get_interview_authorization,
            ipc::interview_mode_preview,
            ipc::compliance_capability,
            ipc::recording_authorization,
            ipc::recoverable_sessions,
            ipc::session_transcript,
            ipc::rescue_overlays,
            ipc::benchmark_report,
            ipc::save_benchmark_report,
            ipc::benchmark_reports,
            ipc::clear_benchmarks,
            ipc::outbound_requests,
            ipc::clear_outbound_requests,
            ipc::session_cost,
            ipc::set_prefer_own_provider_keys,
            ipc::provider_keys,
            ipc::rotate_provider_key,
            ipc::start_recording,
            ipc::stop_recording,
            ipc::recording_status,
            ipc::unfinished_recordings,
            ipc::recover_recording,
            ipc::cleanup_recording,
            ipc::training_modes,
            ipc::training_sessions,
            ipc::training_preflight,
            ipc::calibration_scripts,
            ipc::start_calibration,
            ipc::calibration_state,
            ipc::calibration_advance,
            ipc::calibration_summary,
            ipc::category_readiness,
            ipc::training_plan,
            ipc::next_training_question,
            ipc::skip_training_question,
            ipc::guided_state,
            ipc::start_drill,
            ipc::drill_step,
            ipc::drill_state,
            ipc::drill_summary,
            ipc::answer_improvement,
            ipc::start_training,
            ipc::stop_training,
            ipc::jobblynt_training_jobs,
            ipc::jobblynt_training_package,
            ipc::jobblynt_training_status,
            ipc::jobblynt_training_start,
            ipc::jobblynt_training_pause,
            ipc::jobblynt_training_end,
            ipc::archive_interview,
            ipc::pause_interview,
            ipc::resume_interview,
            ipc::interview_paused,
            ipc::clear_conversation_view,
            ipc::clear_run,
            ipc::undo_clear_run,
            ipc::cleared_run_available,
            ipc::set_answer_language,
            ipc::answer_language,
            ipc::load_training_evidence,
            ipc::clear_training_evidence,
            ipc::training_evidence_summary,
            ipc::pause_training,
            ipc::resume_training,
            ipc::training_status,
            ipc::training_pairs,
            ipc::save_training_pair,
            ipc::update_training_pair,
            ipc::pair_analysis,
            ipc::training_report,
            ipc::training_metrics,
            ipc::set_pair_speaker,
            ipc::set_pair_category,
            ipc::set_pair_voice_approved,
            ipc::reject_training_pair,
            ipc::merge_training_pairs,
            ipc::reassign_training_pair,
            ipc::delete_training_entry,
            ipc::reindex_training_entries,
            ipc::voice_profile,
            ipc::voice_examples,
            ipc::set_voice_enabled,
            ipc::set_answer_voice,
            ipc::set_answer_length,
            ipc::rebuild_voice_profile,
            ipc::reset_voice_profile,
            ipc::set_voice_sample_approved,
            ipc::delete_voice_sample,
            ipc::approve_voice_sample,
            ipc::import_voice_sample,
            ipc::train_voice_from_session,
            ipc::export_voice_profile,
            ipc::import_voice_profile,
            ipc::voice_drift,
            ipc::export_training_data,
            ipc::import_training_data,
            ipc::delete_training_session,
            ipc::reset_training_data,
            ipc::entitlements_status,
            ipc::entitlements_refresh,
            ipc::open_jobblynt,
            edition::community_status,
            edition::set_kaggle_token,
            edition::remove_kaggle_token,
        ]))
        .setup(|app| {
            avatar::start_at_launch(app.handle());
            // The launch check-in. Spawned rather than awaited: the window must
            // appear whatever the network is doing, and the gate renders its
            // own waiting state until this answers.
            let auth = Arc::clone(&app.state::<AppState>().auth);
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                auth.restore(&handle).await;
                // Lifetime is checked once, here, and never again in this
                // process — that is what lets a paid-up user run an interview
                // through a network outage. It needs the session that
                // `restore` just settled, so it runs after rather than beside
                // it. A no-op when billing is unconfigured or the plan is not
                // Lifetime.
                let state = handle.state::<AppState>();
                state
                    .billing
                    .authorize_launch(billing::Caller {
                        app: &handle,
                        auth: &auth,
                    })
                    .await;
            });

            // What the JobBlynt account may do, and the gateway credential every
            // model call uses, kept current while somebody is signed in.
            entitlements::spawn_keeper(app.handle().clone());

            // Overlays follow the sign-in gate.
            //
            // They used to be restored here unconditionally, which put the
            // ticker on screen at launch for somebody who was not signed in and
            // was looking at the sign-in page — an always-on-top window over
            // whatever else they had open, belonging to a session that did not
            // exist.
            //
            // Reconciling on every auth status change instead covers every way
            // a session can begin or end, including the launch check-in below,
            // a completed browser sign-in, sign-out, and a refresh token that
            // turns out to have been revoked.
            let handle = app.handle().clone();
            app.listen(auth::AUTH_STATUS_EVENT, move |_| {
                let handle = handle.clone();
                tauri::async_runtime::spawn(async move {
                    windows::reconcile_for_auth(&handle).await;
                    // The vault is personal now, so it follows the session in
                    // exactly the same way: signing out detaches it rather than
                    // leaving one person's notes searchable by the next.
                    ipc::reconcile_vault_for_auth(&handle).await;
                });
            });
            // And at launch, independently of the status events: once signed
            // in, the remembered overlays are shown and checked on screen.
            let launch = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                windows::restore_on_launch(&launch).await;
            });
            // Answers follow complete questions for as long as the app runs.
            answer::orchestrator::spawn(app.handle());

            // The focused window during an interview is the call, not this.
            // These have to be OS-level to be reachable at all.
            hotkeys::register(app.handle());

            // Index the vault now, rather than waiting for somebody to press
            // refresh.
            //
            // Nothing scanned at startup: the index was only ever built by the
            // settings screen or as a side effect of writing an answer back.
            // So a freshly started application had an empty index, every
            // question was answered from nowhere, and the notes only became
            // searchable after the first answer had already been given without
            // them — which is the opposite of the point.
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let state = handle.state::<AppState>();
                let config = state.config().await;
                if config.vault.path.is_none() {
                    return;
                }
                match state.vault.rescan(&config.vault).await {
                    Ok(report) => {
                        tracing::info!(
                            target: "vault",
                            files = report.indexed,
                            chunks = report.chunks,
                            "vault indexed at startup"
                        );
                        // Chunks arrive without vectors; without this pass the
                        // index stays lexical-only for ever.
                        vault::catchup::embed_outstanding(
                            &state.vault,
                            &config,
                            &state.secrets,
                        )
                        .await;
                    }
                    // A vault that cannot be read must not stop the app; the
                    // settings screen reports it and answers go on without it.
                    Err(error) => {
                        tracing::warn!(target: "vault", %error, "could not index the vault at startup");
                    }
                }
            });

            // Retention, once, at startup.
            //
            // `session_retention_days` has been stored since the first phase of
            // the training work and swept by nobody, which is the worst of both
            // settings: a person who set it believed their old sessions were
            // going. It runs here rather than when a session starts because
            // nothing is running at startup, so there is no directory anybody
            // is writing into, and because a sweep that only happened on the
            // way into training would never run for somebody who has stopped.
            // A failure is logged and nothing else: a disk that will not delete
            // must not stop the application.
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let state = handle.state::<AppState>();
                let config = state.config().await;
                let store = training::store::TrainingStore::new(
                    &state.paths.training_dir,
                    &config.training.sessions_folder,
                );
                if let Err(error) = training::data::sweep(
                    &store,
                    &config.training,
                    None,
                    voice::now_ms(),
                ) {
                    tracing::warn!(
                        target: "training",
                        %error,
                        "the training retention sweep could not finish"
                    );
                }
            });

            // An overlay pinned to a display that gets unplugged would be drawn
            // at coordinates no monitor covers: not hidden, but unreachable.
            windows::supervise_displays(app.handle());
            // Closing the main window ends the session rather than leaving the
            // overlays on screen over a process still holding the microphone.
            windows::supervise_shutdown(app.handle());
            // Always-on-top is right until somebody deliberately goes back to
            // the application: the last window you touched is the one in front.
            windows::supervise_layering(app.handle());
            // During a run the overlays stay in front of everything (see the fn).
            windows::keep_overlays_in_front_during_runs(app.handle());
            // A session nobody can reach, or agents with no session, are ended
            // from here whatever the windows are doing.
            ipc::spawn_session_watchdog(app.handle());
            // The answer window's language switch, as last chosen.
            {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    let state = handle.state::<AppState>();
                    let stored = state.config().await.live.answer_language.clone();
                    crate::language::set_chosen(crate::language::Lang::parse(&stored));
                });
            }
            // Only with JBW_SELFTEST set: drive one interview end to end.
            selftest::spawn_if_requested(app.handle());
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("failed to build the Tauri application");

    // Application exit is a real cancellation barrier, not runtime drop as a
    // substitute for lifecycle ownership. All question children are aborted
    // and joined before the event loop acknowledges exit.
    app.run(|app_handle, event| {
        if matches!(event, tauri::RunEvent::ExitRequested { .. }) {
            let supervisor = app_handle.state::<AppState>().runs.clone();
            tauri::async_runtime::block_on(supervisor.shutdown(app_handle));
            // The Kaggle avatar worker ends with JBWhisper, so its GPU is free
            // and the next start does not queue behind it.
            avatar::kaggle::stop_on_exit(app_handle);
        }
    });

    // `run` blocks until the last window closes; dropping the handle here
    // flushes any buffered log lines before the process exits.
    drop(logging);
}

/// Resolve paths, load configuration, start logging, read credentials.
fn bootstrap() -> Result<(AppState, logging::LoggingHandle)> {
    let paths = AppPaths::resolve()?;
    paths.ensure()?;

    // Migrating before logging is up means the migration's own messages have
    // nowhere to go, so the report is carried out and logged below.
    let (mut config, migration) = AppConfig::load_or_create_reporting(&paths)?;
    // Community Edition: the avatar is MuseTalk on the person's own Kaggle GPU,
    // without the Pro extras (enhancement, system camera, own voice).
    if crate::edition::COMMUNITY {
        let avatar = &mut config.live.avatar;
        avatar.provider = crate::config::AvatarProvider::Worker;
        avatar.musetalk_host = crate::config::MusetalkHost::Kaggle;
        avatar.camera = false;
        avatar.enhance = false;
        avatar.own_voice = false;
        avatar.cloud_relay.clear();
        avatar.cloud_instance.clear();
        // The Second Brain (vault) is a Pro feature: answers come without notes.
        config.privacy.allow_vault_access = false;
    }

    // Holds the non-blocking log writer open for the lifetime of the process.
    let logging = logging::init(&paths, &config.logging)?;

    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        data_dir = %paths.data_dir.display(),
        profile = %config.models.active_profile,
        "starting"
    );

    if !migration.is_noop() {
        tracing::info!(
            target: "migrate",
            from = migration.from,
            to = migration.to,
            backup = migration.backup.as_deref().unwrap_or("none"),
            "the configuration was migrated"
        );
        for change in &migration.changes {
            tracing::info!(target: "migrate", "{change}");
        }
    }

    // Before anything can open a TLS socket.
    stt::install_crypto_provider();

    // Community Edition: no JobBlynt sign-in, billing or gateway. The person's
    // own OpenAI / OpenRouter keys (Credential Manager) are used directly.
    tracing::info!(target: "community", "JBWhisper Community Edition: own keys, Practice only");
    let secrets = SecretStore::load();
    secrets.set_own_key_allowed(true);
    secrets.set_prefers_own_keys(true);

    // The index database opens whether or not a vault is configured; attaching
    // a vault is a separate step the user takes.
    let vault = vault::VaultIndex::open(&paths)?;
    if let Err(error) = vault.configure(&config.vault) {
        // A vault that has moved or been renamed must not stop the app from
        // starting; the settings screen reports it.
        tracing::warn!(%error, "could not attach the configured vault");
    }

    Ok((AppState::new(paths, config, secrets, vault), logging))
}

/// Every renderer command, behind the JobBlynt entitlements.
///
/// A command in a permission group (`entitlements::permission_for_command`)
/// runs only when the account's server-resolved entitlements allow it; the
/// refusal carries the server's code. The snapshot held is at most one TTL old
/// (the keeper refreshes it), and when there is none yet the server is asked
/// before anything runs. Commands outside the groups pass straight through and
/// keep their own checks.
fn gated<F>(inner: F) -> impl Fn(tauri::ipc::Invoke<tauri::Wry>) -> bool + Send + Sync + 'static
where
    F: Fn(tauri::ipc::Invoke<tauri::Wry>) -> bool + Send + Sync + 'static,
{
    let inner = Arc::new(inner);
    move |invoke| {
        let Some(permission) = entitlements::permission_for_command(invoke.message.command())
        else {
            return inner(invoke);
        };
        let app = invoke.message.webview().app_handle().clone();
        let state = app.state::<AppState>();
        // The Community Edition has no sign-in, but its local snapshot still decides.
        if !state.auth.is_enabled() && !crate::edition::COMMUNITY {
            return inner(invoke);
        }
        // Interview training bought in JobBlynt is its own lease, metered on JobBlynt's ledger: while it runs,
        // the training commands it needs are not refused because the plan's own training minutes are used.
        if permission == "training.use" && state.entitlements.ledger.is_active() {
            return inner(invoke);
        }
        match entitlements::quick_decision(&state.entitlements, permission) {
            Some(Ok(())) => inner(invoke),
            Some(Err(error)) => {
                invoke.resolver.reject(error);
                true
            }
            None => {
                let inner = Arc::clone(&inner);
                tauri::async_runtime::spawn(async move {
                    let state = app.state::<AppState>();
                    match state.entitlements.require(&app, permission).await {
                        Ok(()) => {
                            inner(invoke);
                        }
                        Err(error) => invoke.resolver.reject(error),
                    }
                });
                true
            }
        }
    }
}
