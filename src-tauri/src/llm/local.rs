//! Is a local model server actually there?
//!
//! # Why this is not just "did the request work"
//!
//! A local runtime has three states that matter and they need different words.
//! Not installed: nothing is listening, and the answer is a download link. Not
//! started: it is installed but `serve` is not running, and the answer is a
//! command. Running with no model loaded: it answers `/health` and refuses
//! every completion, which is the state that otherwise shows up mid-interview
//! as a provider failure with no explanation.
//!
//! So this probes rather than infers, and reports which of the three it found.
//!
//! # Why it is cheap
//!
//! It runs behind a status light that the settings screen polls and the header
//! shows continuously. A probe that cost a model load would make the indicator
//! more expensive than the thing it indicates, so it asks for the health
//! endpoint and the model list — both of which are metadata — and never sends a
//! completion.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::config::Provider;

/// How long to wait for a server on loopback.
///
/// Short on purpose. This is a status light: a local server that has not
/// answered in two seconds is not one somebody wants to route an interview
/// through, and a slow probe would stall the settings screen behind it.
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// What a probe found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalState {
    /// Answering, with at least one model to route at.
    Ready,
    /// Answering, but holding no model. A completion would fail.
    NoModel,
    /// Nothing is listening on the port.
    Unreachable,
    /// The desktop app is running, but the API server it is separate from is
    /// not.
    ///
    /// The single most confusing state Lizard can be in, and the reason this
    /// exists. Lizard ships two servers: a signed-in desktop app on 7817, and
    /// the OpenAI-compatible API on 8013 that `lizard-llm serve` starts. Having
    /// the app open — signed in, model chosen, everything green in its own
    /// window — does nothing for the API, and on port 8013 that is
    /// indistinguishable from Lizard not being installed at all.
    ///
    /// Reporting it as `Unreachable` sends somebody to start an application
    /// they are looking at.
    ApiNotStarted,
    /// Answering, and refusing every request until somebody signs in.
    ///
    /// Its own state because the advice is unlike every other one here. The
    /// server is installed, running, on the right port and holding a model, and
    /// none of that helps: Lizard locks its whole loopback surface behind a
    /// signed-in session, so an unauthenticated client gets 401 from
    /// `/v1/models` and from every completion after it. Reporting that as
    /// `Unreachable` sent people to restart a server that was already up.
    SignedOut,
    /// Listening, and answering in a way this client did not understand.
    ///
    /// Its own state rather than `Unreachable`, because the two need different
    /// advice: something is there, and pointing the base URL at the wrong port
    /// looks exactly like this.
    Unexpected,
}

impl LocalState {
    pub const fn is_usable(self) -> bool {
        matches!(self, Self::Ready)
    }

    /// One sentence, and where it applies, the command that fixes it.
    pub const fn message(self, provider: Provider) -> &'static str {
        match (self, provider) {
            (Self::Ready, _) => "Connected.",
            (Self::NoModel, Provider::Lizard) => {
                "Lizard is running but has no model loaded. Start it with: lizard-llm serve --model active"
            }
            (Self::NoModel, Provider::Ollama) => {
                "Ollama is running but has no models. Pull one with: ollama pull llama3.2"
            }
            (Self::NoModel, _) => "The server is running but has no model loaded.",
            (Self::Unreachable, Provider::Lizard) => {
                "Lizard is not answering. Start it with: lizard-llm serve --model active"
            }
            (Self::Unreachable, Provider::Ollama) => {
                "Ollama is not answering. Start it with: ollama serve"
            }
            (Self::Unreachable, Provider::LlamaCpp) => {
                "llama.cpp is not answering. Start it with: llama-server -m <model.gguf>"
            }
            (Self::Unreachable, _) => "Nothing is listening on that address.",
            (Self::ApiNotStarted, Provider::Lizard) => {
                "The Lizard app is running, but its API server is not. Start it with: lizard-llm serve --model active"
            }
            (Self::ApiNotStarted, _) => {
                "The application is running, but its API server is not started."
            }
            (Self::SignedOut, Provider::Lizard) => {
                "Lizard's API refused the request as signed out. Sign in to Lizard, then re-check."
            }
            (Self::SignedOut, _) => {
                "The server is running and refusing requests until it is signed in."
            }
            (Self::Unexpected, _) => {
                "Something is listening there but did not answer like an OpenAI-compatible server. Check the address."
            }
        }
    }
}

/// A probe result, for the settings screen and the header light.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalProviderStatus {
    pub provider: Provider,
    pub label: &'static str,
    pub base_url: String,
    pub state: LocalState,
    pub message: &'static str,
    /// Models the server says it holds, capped so a large catalogue cannot
    /// turn a status poll into a large payload.
    pub models: Vec<String>,
    /// How long the probe took, so a server that is up but painfully slow is
    /// visible rather than merely "connected".
    pub latency_ms: u64,
    /// Whether this account may route anything at this provider.
    ///
    /// Reported beside the connection so the UI can explain a server that is
    /// running perfectly and still cannot be selected.
    pub entitled: bool,
}

/// The most models a probe will report.
const MAX_MODELS: usize = 64;

#[derive(Debug, Deserialize)]
struct ModelList {
    #[serde(default)]
    data: Vec<ModelEntry>,
    /// Ollama's native shape, in case a build answers that on `/v1/models`.
    #[serde(default)]
    models: Vec<ModelEntry>,
}

#[derive(Debug, Deserialize)]
struct ModelEntry {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

impl ModelEntry {
    fn label(self) -> Option<String> {
        self.id
            .or(self.name)
            .filter(|value| !value.trim().is_empty())
    }
}

/// Ask one local server what it is doing.
///
/// Never returns an error. A status light that can fail has two failure
/// displays — the state it found and the error finding it — and the second one
/// tells nobody anything they can act on.
pub async fn probe(
    http: &reqwest::Client,
    provider: Provider,
    base_url: &str,
) -> LocalProviderStatus {
    let began = Instant::now();
    let (state, models) = probe_inner(http, provider, base_url).await;
    LocalProviderStatus {
        provider,
        label: provider.label(),
        base_url: base_url.to_owned(),
        state,
        message: state.message(provider),
        models,
        latency_ms: began.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
        // Filled in by the caller, which is the half that knows about billing.
        // `false` here would read as "not entitled" on a machine with billing
        // switched off, so the honest default is the permissive one and the
        // caller always overwrites it.
        entitled: true,
    }
}

async fn probe_inner(
    http: &reqwest::Client,
    provider: Provider,
    base_url: &str,
) -> (LocalState, Vec<String>) {
    // The model list first: it answers the useful question — is there anything
    // to route at — and a server that lists models is unambiguously up.
    let models_url = format!("{}/models", base_url.trim_end_matches('/'));
    match http.get(&models_url).timeout(PROBE_TIMEOUT).send().await {
        Ok(response) if response.status().is_success() => {
            let Ok(list) = response.json::<ModelList>().await else {
                return (LocalState::Unexpected, Vec::new());
            };
            let mut models: Vec<String> = list
                .data
                .into_iter()
                .chain(list.models)
                .filter_map(ModelEntry::label)
                .take(MAX_MODELS)
                .collect();
            models.sort();
            models.dedup();
            if models.is_empty() {
                (LocalState::NoModel, models)
            } else {
                (LocalState::Ready, models)
            }
        }
        // Listening, and refusing. A signed-out Lizard answers 401 here and at
        // every completion after it, so this is worth its own answer rather
        // than the "wrong port" guess below — the port is demonstrably right.
        Ok(response) if matches!(response.status().as_u16(), 401 | 403) => {
            (LocalState::SignedOut, Vec::new())
        }
        // Listening, and unhappy some other way. Fall through to the health
        // endpoint, which distinguishes "up without a model" from "wrong port".
        Ok(_) => (health_only(http, provider, base_url).await, Vec::new()),
        // Nothing on the API port. Before saying so, ask whether the desktop
        // app is up: on 8013 a stopped API and an uninstalled Lizard look
        // identical, and the advice for them is not the same.
        Err(error) if error.is_connect() || error.is_timeout() => {
            if companion_app_is_running(http, provider, base_url).await {
                (LocalState::ApiNotStarted, Vec::new())
            } else {
                (LocalState::Unreachable, Vec::new())
            }
        }
        Err(_) => (LocalState::Unexpected, Vec::new()),
    }
}

/// Whether the provider's desktop application is running, when it has one.
///
/// Only ever narrows the advice. A failure here leaves the caller reporting
/// what it already knew, which is that the API port is dead.
///
/// Asked only when the dead address is one the provider's own `serve` command
/// would bind. Pointed anywhere else, "the app is running, start its API" is
/// confidently wrong advice: starting the API would bind 8013 and the request
/// would still go to whatever was typed. A mistyped address deserves
/// `Unreachable`, which says to check it.
async fn companion_app_is_running(
    http: &reqwest::Client,
    provider: Provider,
    base_url: &str,
) -> bool {
    let Some(url) = provider.companion_app_url() else {
        return false;
    };
    if !serves_api_at(provider, base_url) {
        return false;
    }
    matches!(
        http.get(url).timeout(PROBE_TIMEOUT).send().await,
        Ok(response) if response.status().is_success()
    )
}

/// Whether this address is one the provider's API server would actually bind.
fn serves_api_at(provider: Provider, base_url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(base_url) else {
        return false;
    };
    url.port()
        .is_some_and(|port| provider.api_ports().contains(&port))
}

/// The fallback probe, for a server that would not list models.
async fn health_only(http: &reqwest::Client, provider: Provider, base_url: &str) -> LocalState {
    let Some(path) = provider.health_path() else {
        return LocalState::Unexpected;
    };
    // Health lives at the origin, not under `/v1`.
    let origin = base_url
        .trim_end_matches('/')
        .trim_end_matches("/v1")
        .to_owned();
    match http
        .get(format!("{origin}{path}"))
        .timeout(PROBE_TIMEOUT)
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => LocalState::NoModel,
        Ok(response) if matches!(response.status().as_u16(), 401 | 403) => LocalState::SignedOut,
        Err(error) if error.is_connect() || error.is_timeout() => LocalState::Unreachable,
        // A non-success status and an unclassified transport error say the same
        // thing: something answered, and it was not this API.
        Ok(_) | Err(_) => LocalState::Unexpected,
    }
}

/// Ask a local model to answer one token, so the first real question does not.
///
/// # What this is buying
///
/// A local runtime holds its weights lazily. The first completion after the
/// server starts pays for loading them and for walking the prompt through a
/// cold graph, and on this hardware that is most of the wall clock:
///
/// | model | cold first token | warm first token | generation |
/// |---|---|---|---|
/// | llama-3.2-1b-q8 | 24.6s | 0.10s | ~10 tok/s |
/// | gemma-4-e2b-q4 | 50.6s | ~1.0s | ~4.2 tok/s |
///
/// That cost lands on the first question of an interview — the one moment
/// somebody is least able to wait for it. A ninety-five token answer took 74s
/// cold and 23s warm on gemma-4-e2b, and the difference is entirely this.
///
/// So it is paid at Start instead, while nobody is waiting.
///
/// # Deliberately fire-and-forget
///
/// Never awaited by the caller. Starting an interview must not block for up to
/// a minute on a model that may not even be the one answering, and a failure
/// here is not a reason to refuse the session: the worst case is that the first
/// answer is as slow as it would have been anyway.
///
/// One token, because the goal is to make the weights resident and the graph
/// warm, not to generate anything. The reply is discarded.
pub async fn prewarm(http: &reqwest::Client, provider: Provider, base_url: &str, model: &str) {
    if !provider.is_local() || model.trim().is_empty() {
        return;
    }
    let began = Instant::now();
    let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
    // The real answer instruction, not a bare "hi".
    //
    // Weight residency is the dominant cost and either prompt buys it. The
    // system prompt buys a little more: every answer shares this exact prefix,
    // and a runtime that caches one starts the next question further along.
    // Measured with the weights already resident, first token was 1.7s when the
    // prefix matched and 4.2s when it did not — small next to the 50s load, and
    // free to take.
    let body = serde_json::json!({
        "model": model,
        "messages": [
            { "role": "system", "content": crate::answer::prompt::system_prompt() },
            { "role": "user", "content": "Ready?" },
        ],
        "max_tokens": 1,
        "temperature": 0.0,
        "stream": false,
    });

    // No timeout of its own. A cold load is exactly the thing being waited out,
    // and cutting it short would leave the model half-loaded and the next real
    // question paying the rest.
    match http
        .post(&url)
        .bearer_auth(Provider::LOCAL_PLACEHOLDER_KEY)
        .json(&body)
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => {
            tracing::info!(
                target: "llm",
                provider = provider.as_str(),
                model,
                elapsed_ms = began.elapsed().as_millis() as u64,
                "local model warmed; the first question will not pay for loading it"
            );
        }
        Ok(response) => {
            tracing::warn!(
                target: "llm",
                provider = provider.as_str(),
                status = response.status().as_u16(),
                "could not warm the local model; the first answer will be slower"
            );
        }
        Err(error) => {
            tracing::warn!(
                target: "llm",
                provider = provider.as_str(),
                %error,
                "could not reach the local model to warm it"
            );
        }
    }
}

/// Where to get a local runtime that is not installed.
pub const fn install_url(provider: Provider) -> Option<&'static str> {
    match provider {
        Provider::Lizard => Some("https://lizard-llm.qendryx.com/download.html"),
        Provider::Ollama => Some("https://ollama.com/download"),
        Provider::LlamaCpp => Some("https://github.com/ggml-org/llama.cpp"),
        Provider::OpenAi | Provider::OpenRouter => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A signed-out server is not reported as a stopped one.
    ///
    /// The bug this fixes, stated as a rule. Lizard locks its whole loopback
    /// surface behind a signed-in session, so a running, correctly configured
    /// install answers 401 to everything — and the old probe called that
    /// `Unreachable` and told the user to start a server they were watching
    /// run. The two states must give opposite advice.
    #[test]
    fn a_signed_out_server_is_told_apart_from_a_stopped_one() {
        assert_ne!(
            LocalState::SignedOut.message(Provider::Lizard),
            LocalState::Unreachable.message(Provider::Lizard)
        );
        let signed_out = LocalState::SignedOut.message(Provider::Lizard);
        assert!(
            signed_out.to_ascii_lowercase().contains("sign in"),
            "{signed_out}"
        );
        assert!(
            !signed_out.contains("serve"),
            "a running server must not be told to start: {signed_out}"
        );
        // And it is not usable, whatever the light says.
        assert!(!LocalState::SignedOut.is_usable());
    }

    /// Every state says something, and no two say the same thing.
    ///
    /// A state added without a message inherits a neighbour's advice, which is
    /// how somebody ends up restarting a server that needed signing into.
    #[test]
    fn every_state_has_its_own_advice() {
        let messages: Vec<&str> = [
            LocalState::Ready,
            LocalState::NoModel,
            LocalState::Unreachable,
            LocalState::ApiNotStarted,
            LocalState::SignedOut,
            LocalState::Unexpected,
        ]
        .iter()
        .map(|state| state.message(Provider::Lizard))
        .collect();
        let mut unique = messages.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), messages.len(), "two states share advice");
        assert!(messages.iter().all(|message| !message.is_empty()));
    }

    /// The probe points at Lizard's API, not at its desktop app.
    ///
    /// Lizard runs two servers and they are easy to confuse: 7817 is the
    /// signed-in web UI, and 8013 is the OpenAI-compatible API that
    /// `lizard-llm serve` starts. Only the second can answer a completion, and
    /// Lizard's own README documents it as
    /// `http://127.0.0.1:8013/v1/chat/completions`.
    #[test]
    fn the_probe_points_at_the_api_and_not_at_the_desktop_app() {
        let api = Provider::Lizard.default_base_url();
        assert!(api.contains(":8013"), "got {api}");
        assert!(
            !api.contains(":7817"),
            "7817 is the desktop app; it never serves a completion"
        );
        assert_eq!(Provider::Lizard.health_path(), Some("/health"));

        // And the app's own address is known separately, so the probe can tell
        // "installed and not serving" from "not installed".
        let app = Provider::Lizard
            .companion_app_url()
            .expect("lizard has an app");
        assert!(app.contains(":7817"), "got {app}");
        assert!(!app.contains(":8013"));
    }

    /// A mistyped address is not blamed on the desktop app.
    ///
    /// "The app is running, start its API" would be confidently wrong: starting
    /// it binds 8013, and a request aimed at some other port would still go
    /// nowhere. Only an address `serve` would actually bind gets that advice.
    #[test]
    fn only_a_real_api_port_can_be_blamed_on_a_stopped_api() {
        assert!(serves_api_at(Provider::Lizard, "http://127.0.0.1:8013/v1"));
        assert!(serves_api_at(Provider::Lizard, "http://127.0.0.1:8014/v1"));
        assert!(!serves_api_at(Provider::Lizard, "http://127.0.0.1:1/v1"));
        assert!(!serves_api_at(Provider::Lizard, "http://127.0.0.1:7817/v1"));
        // A provider with no separate API server never claims one.
        assert!(!serves_api_at(
            Provider::Ollama,
            "http://127.0.0.1:11434/v1"
        ));
        assert!(!serves_api_at(Provider::Lizard, "not a url"));
    }

    /// Only a provider with a separate desktop app has one to look for.
    #[test]
    fn a_bare_server_has_no_companion_app_to_blame() {
        // Ollama and llama.cpp are one process each. Reporting "the app is
        // running but the API is not" for them would be nonsense.
        assert_eq!(Provider::Ollama.companion_app_url(), None);
        assert_eq!(Provider::LlamaCpp.companion_app_url(), None);
    }

    /// The three ways Lizard can fail give three different instructions.
    ///
    /// This is the bug this state exists for: the app open and signed in, the
    /// API not started, and a probe telling somebody to start an application
    /// they are looking at.
    #[test]
    fn a_running_app_without_its_api_is_not_told_to_start_the_app() {
        let not_started = LocalState::ApiNotStarted.message(Provider::Lizard);
        assert!(not_started.contains("serve"), "{not_started}");
        assert!(
            not_started.contains("API server is not"),
            "it must say which half is missing: {not_started}"
        );
        assert_ne!(
            not_started,
            LocalState::Unreachable.message(Provider::Lizard)
        );
        assert!(!LocalState::ApiNotStarted.is_usable());
    }

    #[test]
    fn every_local_provider_has_somewhere_to_get_it() {
        // A status light that says "not installed" and offers nowhere to go is
        // a dead end.
        for provider in Provider::ALL.iter().filter(|p| p.is_local()) {
            assert!(
                install_url(*provider).is_some(),
                "{provider} has no install link"
            );
        }
        // And the hosted ones have none, because there is nothing to install.
        assert!(install_url(Provider::OpenAi).is_none());
        assert!(install_url(Provider::OpenRouter).is_none());
    }

    #[test]
    fn only_ready_is_usable() {
        assert!(LocalState::Ready.is_usable());
        for state in [
            LocalState::NoModel,
            LocalState::Unreachable,
            LocalState::Unexpected,
        ] {
            assert!(!state.is_usable(), "{state:?} must not be routable");
        }
    }

    #[test]
    fn a_server_with_no_model_is_not_reported_as_unreachable() {
        // The two need different advice: one is "start it", the other is "load
        // a model into the thing you already started". Collapsing them sends
        // people to restart a server that was already running.
        assert_ne!(LocalState::NoModel, LocalState::Unreachable);
        assert!(LocalState::NoModel
            .message(Provider::Lizard)
            .contains("no model"));
        assert!(LocalState::Unreachable
            .message(Provider::Lizard)
            .contains("not answering"));
    }

    #[test]
    fn every_unreachable_message_names_the_command_that_fixes_it() {
        for (provider, expected) in [
            (Provider::Lizard, "lizard-llm serve"),
            (Provider::Ollama, "ollama serve"),
            (Provider::LlamaCpp, "llama-server"),
        ] {
            assert!(
                LocalState::Unreachable.message(provider).contains(expected),
                "{provider} should say how to start it"
            );
        }
    }

    #[test]
    fn the_model_list_reads_both_shapes() {
        // OpenAI-compatible servers answer `{"data": [...]}`; Ollama's native
        // surface answers `{"models": [...]}`. A build that answers the second
        // on `/v1/models` should not read as having no models.
        let openai: ModelList = serde_json::from_value(serde_json::json!({
            "data": [{ "id": "llama-3-2-1b-instruct-gguf-q8_0" }]
        }))
        .expect("parses");
        assert_eq!(
            openai
                .data
                .into_iter()
                .filter_map(ModelEntry::label)
                .count(),
            1
        );

        let ollama: ModelList = serde_json::from_value(serde_json::json!({
            "models": [{ "name": "llama3.2:3b" }]
        }))
        .expect("parses");
        assert_eq!(
            ollama
                .models
                .into_iter()
                .filter_map(ModelEntry::label)
                .count(),
            1
        );
    }

    #[test]
    fn a_blank_model_name_is_not_a_model() {
        let entry: ModelEntry =
            serde_json::from_value(serde_json::json!({ "id": "   " })).expect("parses");
        assert!(entry.label().is_none());
    }

    #[test]
    fn the_probe_timeout_is_short_enough_for_a_status_light() {
        // This runs behind an indicator the settings screen polls. A long
        // timeout would make the light more expensive than what it reports.
        assert!(PROBE_TIMEOUT <= Duration::from_secs(3));
    }

    #[test]
    fn the_default_base_urls_are_loopback() {
        // The property that makes these local at all. A "local" provider
        // pointed at a public host would send interview content off the
        // machine while the UI called it local.
        for provider in Provider::ALL.iter().filter(|p| p.is_local()) {
            let url = provider.default_base_url();
            assert!(
                url.starts_with("http://127.0.0.1:"),
                "{provider} defaults to {url}, which is not loopback"
            );
        }
    }

    #[test]
    fn warming_is_a_local_only_courtesy() {
        // A hosted provider has nothing resident to make resident, and a
        // request would be a charge for nothing. The guard is at the top of
        // `prewarm`; this pins the reason.
        let source = include_str!("local.rs");
        let body = source
            .split_once("pub async fn prewarm(")
            .expect("the warm-up")
            .1
            .split_once(
                "
/// Where to get a local runtime",
            )
            .expect("its end")
            .0;

        assert!(
            body.contains("if !provider.is_local()"),
            "a hosted provider must not be sent a warm-up request"
        );
        // One token. The goal is residency, not generation.
        assert!(body.contains(r#""max_tokens": 1"#));
        // And it warms the prefix every answer actually shares.
        assert!(body.contains("system_prompt()"));
    }

    #[test]
    fn warming_has_no_timeout_of_its_own() {
        // The cold load is the thing being waited out. Cutting it short would
        // leave the model half-loaded and the first real question paying the
        // rest — which is the cost this exists to move.
        let source = include_str!("local.rs");
        let body = source
            .split_once("pub async fn prewarm(")
            .expect("the warm-up")
            .1
            .split_once(
                "
/// Where to get a local runtime",
            )
            .expect("its end")
            .0;
        assert!(
            !body.contains(".timeout("),
            "the warm-up must not cut a cold load short"
        );
    }
}
