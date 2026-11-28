//! Experimental: JBWhisper starts the MuseTalk worker on Kaggle by itself.
//!
//! When the Live Avatar is MuseTalk on Kaggle, JBWhisper does at launch what
//! `tools/live-avatar-worker/kaggle/start.py --no-upload` does by hand: it
//! pushes the notebook (worker code and run settings inside it) on a free T4
//! with the person's own Kaggle token, follows the run's private ntfy.sh topic
//! for progress, and writes the tunnel address where the avatar window reads
//! it. A run that is already going (JBWhisper restarted) is picked up, not
//! started twice. The prepared avatar must already be in the person's private
//! dataset `<user>/jbw-live-avatar-kit` (made once with `start.py --video`).
//!
//! The phase goes to every window as [`WORKER_EVENT`]: `off` (red),
//! `starting` (orange), `ready` (the address is known; the window turns green
//! once its own connection is up), `failed` (red, with Kaggle's reason).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};

use crate::config::{AvatarProvider, MusetalkHost};
use crate::error::{AppError, Result};
use crate::state::AppState;

/// The worker's phase changed: `{ "phase": …, "detail": … }`.
pub const WORKER_EVENT: &str = "avatar://worker";

const API: &str = "https://api.kaggle.com/v1";
const KERNEL_SLUG: &str = "jbw-live-avatar";
const KIT_SLUG: &str = "jbw-live-avatar-kit";
/// The run this JBWhisper started or picked up (kernel and relay topic).
const RUN_FILE: &str = "avatar/kaggle-run.json";
/// Free GPU hours are counted: the worker stops itself when no avatar window
/// is connected for this long, and after the limit in any case. While
/// JBWhisper runs its window stays connected, so this only ends a worker
/// whose JBWhisper is gone without stopping it (a crash, a power cut).
const IDLE_MINUTES: u32 = 3;
/// Kaggle ends a GPU session after 12 hours; the worker stops itself just
/// before, so a live meeting is never cut by JBWhisper (was 2 hours).
const MAX_MINUTES: u32 = 11 * 60 + 40;

/// The worker code travels inside the notebook (a few kB), exactly as
/// `start.py` packs it, so a code change needs no dataset upload.
const CODE: [(&str, &str); 7] = [
    (
        "server.py",
        include_str!("../../../tools/live-avatar-worker/server.py"),
    ),
    // Experimental own voice: the worker's side and the voice service.
    (
        "own_voice.py",
        include_str!("../../../tools/live-avatar-worker/own_voice.py"),
    ),
    (
        "tts_service.py",
        include_str!("../../../tools/live-avatar-worker/tts_service.py"),
    ),
    (
        "engines/__init__.py",
        include_str!("../../../tools/live-avatar-worker/engines/__init__.py"),
    ),
    (
        "engines/mock.py",
        include_str!("../../../tools/live-avatar-worker/engines/mock.py"),
    ),
    (
        "engines/musetalk_engine.py",
        include_str!("../../../tools/live-avatar-worker/engines/musetalk_engine.py"),
    ),
    (
        "prepare_avatar.py",
        include_str!("../../../tools/live-avatar-worker/kaggle/prepare_avatar.py"),
    ),
];
const KERNEL: &str = include_str!("../../../tools/live-avatar-worker/kaggle/kernel.py");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Off,
    Starting,
    Ready,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkerStatus {
    pub phase: Phase,
    pub detail: String,
}

static STATUS: Mutex<Option<WorkerStatus>> = Mutex::new(None);
/// One launcher at a time (launch, settings change and the retry button may
/// all ask at once).
static FOLLOWING: AtomicBool = AtomicBool::new(false);

pub fn status() -> WorkerStatus {
    STATUS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .unwrap_or(WorkerStatus {
            phase: Phase::Off,
            detail: "Not started".into(),
        })
}

pub(crate) fn set(app: &AppHandle, phase: Phase, detail: impl Into<String>) {
    let next = WorkerStatus {
        phase,
        detail: detail.into(),
    };
    let mut current = STATUS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if current.as_ref() == Some(&next) {
        return;
    }
    tracing::info!(target: "live", phase = ?next.phase, detail = %next.detail, "kaggle worker");
    *current = Some(next.clone());
    drop(current);
    let _ = app.emit(WORKER_EVENT, &next);
}

#[derive(Debug, Serialize, Deserialize)]
struct RunFile {
    kernel: String,
    relay: String,
    /// Which worker code the run carries ([`code_version`]), for the log; a
    /// running worker is used whatever its version.
    #[serde(default)]
    code: String,
    /// The run's own secret: a `shutdown` message with it stops the worker,
    /// which ends the Kaggle run (JBWhisper closing, or an old version).
    #[serde(default)]
    stop: String,
}

/// A fingerprint of the worker code built into this JBWhisper (FNV-1a, stable
/// across builds), so an update never reconnects to a worker with old code.
fn code_version() -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for (name, source) in CODE.iter().chain(std::iter::once(&("kernel.py", KERNEL))) {
        for byte in name.bytes().chain(source.bytes()) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{hash:016x}")
}

/// Start (or pick up) the Kaggle worker when the avatar is MuseTalk on Kaggle.
/// Returns at once; progress arrives as [`WORKER_EVENT`].
pub fn ensure_started(app: &AppHandle) {
    if FOLLOWING.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(error) = run(&app).await {
            set(&app, Phase::Failed, error.to_string());
        }
        FOLLOWING.store(false, Ordering::SeqCst);
    });
}

async fn wanted(app: &AppHandle) -> bool {
    let settings = app.state::<AppState>().config().await.live.avatar;
    settings.provider == AvatarProvider::Worker && settings.musetalk_host == MusetalkHost::Kaggle
}

/// The person's Kaggle token: `KAGGLE_API_TOKEN`, or `%USERPROFILE%\.kaggle\access_token`.
fn token() -> Result<String> {
    // Community Edition: the token the person saved in Settings (Credential Manager).
    if let Some(value) = crate::edition::kaggle_token() {
        return Ok(value);
    }
    if let Ok(value) = std::env::var("KAGGLE_API_TOKEN") {
        let value = value.trim().to_owned();
        if !value.is_empty() {
            return Ok(std::fs::read_to_string(&value)
                .map(|t| t.trim().to_owned())
                .unwrap_or(value));
        }
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .unwrap_or_default();
    let dir = std::path::Path::new(&home).join(".kaggle");
    for name in ["access_token", "access_token.txt"] {
        if let Ok(value) = std::fs::read_to_string(dir.join(name)) {
            let value = value.trim().to_owned();
            if !value.is_empty() {
                return Ok(value);
            }
        }
    }
    Err(AppError::validation(
        "No Kaggle token: create one at kaggle.com → Settings → API and add it in JBWhisper under Live avatar",
    ))
}

struct Kaggle {
    http: reqwest::Client,
    token: String,
}

impl Kaggle {
    async fn call(
        &self,
        service: &str,
        method: &str,
        body: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let response = self
            .http
            .post(format!("{API}/{service}/{method}"))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .map_err(|error| AppError::validation(format!("Kaggle is not reachable: {error}")))?;
        let code = response.status();
        let text = response.text().await.unwrap_or_default();
        if !code.is_success() {
            let reason = if code.as_u16() == 401 || code.as_u16() == 403 {
                "Kaggle refused the token (renew it under kaggle.com → Settings → API)".to_owned()
            } else {
                format!(
                    "Kaggle answered {code}: {}",
                    text.chars().take(200).collect::<String>()
                )
            };
            return Err(AppError::validation(reason));
        }
        Ok(serde_json::from_str(&text).unwrap_or(serde_json::Value::Null))
    }

    async fn username(&self) -> Result<String> {
        let who = self
            .call(
                "security.OAuthService",
                "IntrospectToken",
                serde_json::json!({ "token": self.token }),
            )
            .await?;
        who.get("username")
            .and_then(serde_json::Value::as_str)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| AppError::validation("Kaggle did not say whose token this is"))
    }

    /// `RUNNING`, `QUEUED`, `COMPLETE`, `ERROR`, `CANCEL_…`, plus Kaggle's reason.
    /// Delete JBWhisper's own avatar notebook. Kaggle's API has no cancel
    /// for a queued run (it needs a session id Kaggle never returns), and
    /// queued runs count towards its 2 GPU sessions: deleting the notebook
    /// ends every run of it at once. JBWhisper pushes it again on the next
    /// start, with all its code, so nothing is lost.
    async fn delete_notebook(&self, kernel: &str) -> bool {
        let (user, slug) = kernel.split_once('/').unwrap_or(("", kernel));
        if slug != KERNEL_SLUG {
            // Only the notebook JBWhisper made, never one the person named.
            return false;
        }
        self.call(
            "kernels.KernelsApiService",
            "DeleteKernel",
            serde_json::json!({ "userName": user, "kernelSlug": slug }),
        )
        .await
        .is_ok()
    }

    async fn run_status(&self, kernel: &str) -> Result<(String, String)> {
        let (user, slug) = kernel.split_once('/').unwrap_or(("", kernel));
        let answer = self
            .call(
                "kernels.KernelsApiService",
                "GetKernelSessionStatus",
                serde_json::json!({ "userName": user, "kernelSlug": slug }),
            )
            .await?;
        let text = |key: &str| {
            answer
                .get(key)
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        Ok((status_word(&text("status")), text("failureMessage")))
    }
}

/// Kaggle's status word. `QUEUED` is the protocol's default value and is left
/// out of the answer, so an empty status means queued (seen 2026-11-21:
/// `{}` for a run waiting behind the notebook's previous version).
fn status_word(raw: &str) -> String {
    let word = raw.trim().to_ascii_uppercase();
    if word.is_empty() {
        "QUEUED".to_owned()
    } else {
        word
    }
}

fn is_live(status: &str) -> bool {
    status.contains("RUNNING") || status.contains("QUEUED") || status.contains("NEW")
}

fn has_ended(status: &str) -> bool {
    ["COMPLETE", "ERROR", "CANCEL", "FAILED"]
        .iter()
        .any(|word| status.contains(word))
}

/// The notebook text: run settings and worker code first, then kernel.py.
fn notebook(avatar_id: &str, relay: &str, stop: &str) -> String {
    let quote = |value: &str| serde_json::to_string(value).unwrap_or_default();
    let mut text = String::from("import os\n");
    for (key, value) in [
        ("JBW_AVATAR_ID", avatar_id.to_owned()),
        ("JBW_IDLE_MINUTES", IDLE_MINUTES.to_string()),
        ("JBW_MAX_MINUTES", MAX_MINUTES.to_string()),
        ("JBW_RELAY", relay.to_owned()),
        ("JBW_FPS", "20".to_owned()),
        ("JBW_WINDOW", "12".to_owned()),
        ("JBW_STOP_TOKEN", stop.to_owned()),
    ] {
        text.push_str(&format!("os.environ[{}] = {}\n", quote(key), quote(&value)));
    }
    // A dict of base64 strings in JSON syntax is also a Python literal.
    let code: serde_json::Map<String, serde_json::Value> = CODE
        .iter()
        .map(|(name, source)| {
            (
                (*name).to_owned(),
                serde_json::Value::String(base64::engine::general_purpose::STANDARD.encode(source)),
            )
        })
        .collect();
    text.push_str(&format!("JBW_CODE = {}\n", serde_json::Value::Object(code)));
    text.push_str(KERNEL);
    text
}

/// A private, unguessable topic for this run's progress lines.
fn new_relay() -> String {
    format!("https://ntfy.sh/jbw-{}", random_hex())
}

/// 128 unpredictable bits as hex.
fn random_hex() -> String {
    use std::hash::{BuildHasher, Hasher};
    // Each RandomState carries fresh keys from the OS's random source; two of
    // them over the clock give 128 unpredictable bits without another crate.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let part = || {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u128(nanos);
        hasher.write_u32(std::process::id());
        hasher.finish()
    };
    format!("{:016x}{:016x}", part(), part())
}

/// New lines on the relay topic since `since` ("all" at first).
/// The relay's lines not read before. ntfy's `since=<id>` also returns the
/// messages from that message's second, so the last lines came back on every
/// poll: the worker address was "new" every 10 s and the avatar window
/// reconnected each time, cutting Agent 02's voice and face (seen 2026-11-21).
/// Every message is taken once, by its id.
pub(crate) async fn relay_lines(
    http: &reqwest::Client,
    relay: &str,
    since: &mut String,
    seen: &mut std::collections::HashSet<String>,
) -> Vec<String> {
    let Ok(response) = http
        .get(format!("{relay}/json?poll=1&since={since}"))
        .send()
        .await
    else {
        return Vec::new();
    };
    let Ok(body) = response.text().await else {
        return Vec::new();
    };
    new_relay_lines(&body, since, seen)
}

/// The messages in one relay answer that were not taken before.
fn new_relay_lines(
    body: &str,
    since: &mut String,
    seen: &mut std::collections::HashSet<String>,
) -> Vec<String> {
    let mut lines = Vec::new();
    for raw in body.lines() {
        let Ok(event) = serde_json::from_str::<serde_json::Value>(raw) else {
            continue;
        };
        if event.get("event").and_then(serde_json::Value::as_str) == Some("message") {
            let id = event
                .get("id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            if !id.is_empty() {
                if !seen.insert(id.to_owned()) {
                    continue;
                }
                id.clone_into(since);
            }
            if let Some(message) = event.get("message").and_then(serde_json::Value::as_str) {
                lines.push(message.to_owned());
            }
        }
    }
    lines
}

/// A progress line from the notebook, worded for the window.
fn progress(line: &str) -> Option<String> {
    let line = line.trim();
    if let Some(step) = line.strip_prefix("JBW step ") {
        return Some(format!("Kaggle worker: step {step}"));
    }
    if let Some(error) = line.strip_prefix("JBW error: ") {
        return Some(format!("Kaggle worker error: {error}"));
    }
    line.strip_prefix("JBW worker: ")
        .map(|fact| format!("Kaggle worker: {fact}"))
}

pub(crate) fn worker_url(line: &str) -> Option<String> {
    let rest = line.split("JBW_WORKER_URL=").nth(1)?;
    let url: String = rest.chars().take_while(|c| !c.is_whitespace()).collect();
    (url.starts_with("wss://") && url.ends_with(".trycloudflare.com")).then_some(url)
}

async fn run(app: &AppHandle) -> Result<()> {
    if !wanted(app).await {
        return Ok(());
    }
    let state = app.state::<AppState>();
    let data = state.paths.data_dir.clone();
    let url_file = data.join(super::KAGGLE_URL_FILE);
    let run_file = data.join(RUN_FILE);
    set(app, Phase::Starting, "Checking Kaggle…");

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|error| AppError::internal(format!("http client: {error}")))?;
    let kaggle = Kaggle {
        http: http.clone(),
        token: token()?,
    };
    let settings = state.config().await.live.avatar;
    let kernel = if settings.kaggle_kernel.contains('/') {
        settings.kaggle_kernel.clone()
    } else {
        format!("{}/{KERNEL_SLUG}", kaggle.username().await?)
    };

    // A run this JBWhisper (or its last launch) started and still going is
    // picked up: its relay replays the address from the start.
    let previous: Option<RunFile> = std::fs::read_to_string(&run_file)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .filter(|run: &RunFile| run.kernel == kernel);
    // A notebook that is gone (deleted at Kaggle) has no run: a new one is
    // pushed, which creates it again.
    let current = kaggle
        .run_status(&kernel)
        .await
        .map(|(status, _)| status)
        .unwrap_or_default();
    let relay = match previous {
        // A worker that is already running is used as it is (the person's
        // rule); JBWhisper ends it when it closes.
        Some(run) if is_live(&current) => {
            set(
                app,
                Phase::Starting,
                "Kaggle worker already running – reconnecting…",
            );
            run.relay
        }
        _ => {
            // Whatever address is left over belongs to a run that is gone.
            let _ = std::fs::remove_file(&url_file);
            super::announce_settings(app).await;
            let relay = new_relay();
            let stop = random_hex();
            set(app, Phase::Starting, "Starting a free T4 GPU on Kaggle…");
            let (user, _) = kernel.split_once('/').unwrap_or_default();
            let request = serde_json::json!({
                "slug": kernel,
                "newTitle": KERNEL_SLUG,
                "text": notebook(&settings.musetalk_avatar_id, &relay, &stop),
                "language": "python",
                "kernelType": "script",
                "isPrivate": true,
                "enableGpu": true,
                "enableTpu": false,
                "enableInternet": true,
                "datasetDataSources": [format!("{user}/{KIT_SLUG}")],
                "sessionTimeoutSeconds": (MAX_MINUTES + 40) * 60,
                "machineShape": "NvidiaTeslaT4",
            });
            let mut pushed = kaggle
                .call("kernels.KernelsApiService", "SaveKernel", request.clone())
                .await?;
            let refused = |answer: &serde_json::Value| {
                answer
                    .get("error")
                    .and_then(serde_json::Value::as_str)
                    .filter(|e| !e.is_empty())
                    .map(str::to_owned)
            };
            if refused(&pushed).is_some_and(|error| error.contains("GPU session count")) {
                // Our own runs left behind (queued ones count too, and none is
                // a worker this JBWhisper could reuse): clear the notebook and
                // push once more.
                set(
                    app,
                    Phase::Starting,
                    "Clearing old Kaggle runs of this notebook…",
                );
                if kaggle.delete_notebook(&kernel).await {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    pushed = kaggle
                        .call("kernels.KernelsApiService", "SaveKernel", request)
                        .await?;
                }
            }
            if let Some(error) = refused(&pushed) {
                // e.g. "Maximum batch GPU session count of 2 reached" by
                // other notebooks of the account.
                return Err(AppError::validation(format!(
                    "Kaggle did not start the worker: {error}"
                )));
            }
            if let Some(parent) = run_file.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let record = RunFile {
                kernel: kernel.clone(),
                relay: relay.clone(),
                code: code_version(),
                stop,
            };
            let _ = std::fs::write(
                &run_file,
                serde_json::to_string(&record).unwrap_or_default(),
            );
            set(
                app,
                Phase::Starting,
                "Kaggle worker queued – about 4 minutes until it is ready",
            );
            relay
        }
    };

    // Follow the run until it ends (idle stop, time limit, error) or the
    // avatar is no longer MuseTalk on Kaggle.
    let mut since = "all".to_owned();
    let mut seen = std::collections::HashSet::new();
    let mut ready = false;
    let mut last_status = std::time::Instant::now() - Duration::from_secs(60);
    loop {
        if !wanted(app).await {
            set(app, Phase::Off, "Live Avatar is not MuseTalk on Kaggle");
            return Ok(());
        }
        for line in relay_lines(&http, &relay, &mut since, &mut seen).await {
            if let Some(url) = worker_url(&line) {
                ready = true;
                set(app, Phase::Ready, "Kaggle worker ready – connecting");
                // Only a new address reconnects the window: a reconnect drops
                // the voice and face of an answer that is playing.
                let known = std::fs::read_to_string(&url_file).unwrap_or_default();
                if known.trim() == url {
                    continue;
                }
                if let Some(parent) = url_file.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = std::fs::write(&url_file, &url);
                super::announce_settings(app).await;
            } else if line.contains("JBW_WORKER_STOPPED") {
                ready = false;
            } else if !ready {
                if let Some(text) = progress(&line) {
                    set(app, Phase::Starting, text);
                }
            }
        }
        // Kaggle's own status: often while starting, rarely once ready.
        let every = if ready {
            Duration::from_secs(30)
        } else {
            Duration::from_secs(8)
        };
        if last_status.elapsed() >= every {
            last_status = std::time::Instant::now();
            if let Ok((status, failure)) = kaggle.run_status(&kernel).await {
                if has_ended(&status) {
                    let _ = std::fs::remove_file(&url_file);
                    let _ = std::fs::remove_file(&run_file);
                    super::announce_settings(app).await;
                    if status.contains("ERROR") || status.contains("FAILED") {
                        set(
                            app,
                            Phase::Failed,
                            format!(
                                "The Kaggle run failed: {}",
                                if failure.is_empty() { status } else { failure }
                            ),
                        );
                    } else {
                        set(app, Phase::Off, "The Kaggle worker stopped (idle or time limit) – Start to run it again");
                    }
                    return Ok(());
                }
                if !ready && status.contains("QUEUED") {
                    set(
                        app,
                        Phase::Starting,
                        "Queued at Kaggle – waiting for a free T4 GPU",
                    );
                }
            }
        }
        tokio::time::sleep(if ready {
            Duration::from_secs(10)
        } else {
            Duration::from_secs(3)
        })
        .await;
    }
}

/// A run JBWhisper has told to stop and the helper still watches (the run
/// file's fields plus the address it had).
const STOPPING_FILE: &str = "avatar/kaggle-stopping.json";
/// The longest the hidden helper keeps making sure a run ends.
const HELPER_MINUTES: u64 = 10;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Stopping {
    kernel: String,
    relay: String,
    stop: String,
    #[serde(default)]
    url: String,
}

/// The line on the run's relay that ends it: the notebook reads its relay
/// at start and every 15 s, so a run that is still queued or starting ends
/// too, the moment Kaggle starts it (it has no address to be told on yet).
fn cancel_line(stop: &str) -> String {
    format!("JBW_CANCEL {stop}")
}

/// Tell one run to end, both ways: the cancel line on its relay (kept there
/// for hours, so it also reaches a run that has not started yet) and the
/// `shutdown` message over its connection (instant when it is running).
/// Quiet and bounded to a few seconds.
async fn tell_to_stop(http: &reqwest::Client, run: &Stopping) -> bool {
    use futures_util::SinkExt as _;
    let posted = tokio::time::timeout(
        Duration::from_secs(5),
        http.post(&run.relay).body(cancel_line(&run.stop)).send(),
    )
    .await
    .is_ok_and(|sent| sent.is_ok_and(|answer| answer.status().is_success()));
    let mut told = false;
    if run.url.starts_with("wss://") {
        let message = serde_json::json!({ "type": "shutdown", "token": run.stop }).to_string();
        told = tokio::time::timeout(Duration::from_secs(5), async {
            let (mut stream, _) = tokio_tungstenite::connect_async(run.url.as_str())
                .await
                .ok()?;
            stream
                .send(tokio_tungstenite::tungstenite::Message::text(message))
                .await
                .ok()?;
            let _ = stream.close(None).await;
            Some(())
        })
        .await
        .is_ok_and(|sent| sent.is_some());
    }
    posted || told
}

/// Stop the worker this JBWhisper started, whatever state it is in (queued,
/// starting, running), then hand it to the hidden helper that makes sure it
/// ends. Kaggle frees the GPU at once instead of after the idle limit, and
/// the next start does not queue behind it. Runs while JBWhisper closes.
pub async fn stop_worker(data_dir: &std::path::Path) {
    let run_file = data_dir.join(RUN_FILE);
    let url_file = data_dir.join(super::KAGGLE_URL_FILE);
    let run: Option<RunFile> = std::fs::read_to_string(&run_file)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok());
    let Some(run) = run.filter(|run| !run.stop.is_empty()) else {
        tracing::info!(target: "live", "no Kaggle worker of this JBWhisper to stop");
        return;
    };
    let stopping = Stopping {
        kernel: run.kernel,
        relay: run.relay,
        stop: run.stop,
        url: std::fs::read_to_string(&url_file)
            .unwrap_or_default()
            .trim()
            .to_owned(),
    };
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap_or_default();
    if tell_to_stop(&http, &stopping).await {
        tracing::info!(target: "live", "kaggle worker told to stop");
    } else {
        tracing::warn!(target: "live", "kaggle worker not reached; the helper keeps trying");
    }
    let _ = std::fs::write(
        data_dir.join(STOPPING_FILE),
        serde_json::to_string(&stopping).unwrap_or_default(),
    );
    let _ = std::fs::remove_file(&url_file);
    let _ = std::fs::remove_file(&run_file);
}

/// `sb-interviewer --stop-kaggle-worker <data dir>`: the hidden helper.
pub const STOP_HELPER_ARG: &str = "--stop-kaggle-worker";

/// Start the hidden helper that makes sure a stopped run really ends, even
/// after JBWhisper itself is gone. Once per process.
pub fn spawn_stop_helper(data_dir: &std::path::Path) {
    static SPAWNED: AtomicBool = AtomicBool::new(false);
    if !data_dir.join(STOPPING_FILE).exists() || SPAWNED.swap(true, Ordering::SeqCst) {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut command = std::process::Command::new(exe);
    command
        .arg(STOP_HELPER_ARG)
        .arg(data_dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        // No window, not tied to JBWhisper's console or lifetime.
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(DETACHED_PROCESS | CREATE_NO_WINDOW);
    }
    match command.spawn() {
        Ok(_) => tracing::info!(target: "live", "kaggle stop helper started"),
        Err(error) => tracing::warn!(target: "live", %error, "kaggle stop helper did not start"),
    }
}

/// The helper's whole life: until Kaggle reports the run ended, tell it to
/// stop again every 20 s (at most [`HELPER_MINUTES`]). A run still queued
/// keeps the cancel line on its relay and ends itself once Kaggle starts it.
/// Notes go to `logs/kaggle-stop.log`; returns the process exit code.
pub fn stop_helper_main(data_dir: &std::path::Path) -> i32 {
    let file = data_dir.join(STOPPING_FILE);
    let log_path = data_dir.join("logs").join("kaggle-stop.log");
    let note = |text: &str| {
        use std::io::Write as _;
        if let Ok(mut log) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
        {
            let _ = writeln!(log, "{} {text}", crate::ingest::training::now_rfc3339());
        }
    };
    let Some(run) = std::fs::read_to_string(&file)
        .ok()
        .and_then(|text| serde_json::from_str::<Stopping>(&text).ok())
    else {
        return 0;
    };
    let ended = tauri::async_runtime::block_on(async {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .unwrap_or_default();
        let kaggle = token().ok().map(|token| Kaggle {
            http: http.clone(),
            token,
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(HELPER_MINUTES * 60);
        let mut unknown = 0;
        while std::time::Instant::now() < deadline {
            // JBWhisper was opened again and started its own run of the same
            // notebook: Kaggle's status is now that run's, so it is neither
            // read nor acted on (the helper once nearly deleted the new run
            // as "queued"). The old run still gets its stop, by its own relay
            // and address, which the new run does not share.
            if newer_run(data_dir, &run.stop) {
                tell_to_stop(&http, &run).await;
                note(&format!(
                    "{}: JBWhisper started a new run; told the old one to stop and left",
                    run.kernel
                ));
                return true;
            }
            let status = match &kaggle {
                Some(kaggle) => kaggle
                    .run_status(&run.kernel)
                    .await
                    .map(|(status, _)| status)
                    .ok(),
                None => None,
            };
            match status {
                Some(status) if has_ended(&status) => {
                    note(&format!("{} ended ({status})", run.kernel));
                    return true;
                }
                Some(status) if status.contains("QUEUED") => {
                    // Not started: the cancel line would end it only once
                    // Kaggle starts it, and until then it holds one of the 2
                    // GPU sessions ("Maximum batch GPU session count of 2
                    // reached" on the next start, 2026-11-21). Gone at once.
                    tell_to_stop(&http, &run).await;
                    let deleted = match &kaggle {
                        Some(kaggle) => kaggle.delete_notebook(&run.kernel).await,
                        None => false,
                    };
                    note(&format!(
                        "{} still queued: {}",
                        run.kernel,
                        if deleted {
                            "notebook deleted, the run is gone"
                        } else {
                            "it ends itself when Kaggle starts it"
                        }
                    ));
                    return true;
                }
                Some(status) => {
                    let told = tell_to_stop(&http, &run).await;
                    note(&format!(
                        "{} {status}: told to stop again ({told})",
                        run.kernel
                    ));
                }
                None => {
                    // No answer (no token, no network, notebook gone).
                    unknown += 1;
                    tell_to_stop(&http, &run).await;
                    if unknown >= 3 {
                        note(&format!(
                            "{}: no status from Kaggle; the cancel line is on its relay",
                            run.kernel
                        ));
                        return true;
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(20)).await;
        }
        note(&format!(
            "{}: still not ended after {HELPER_MINUTES} minutes",
            run.kernel
        ));
        false
    });
    // A newer stop may have replaced the file meanwhile: only this one goes.
    let current = std::fs::read_to_string(&file)
        .ok()
        .and_then(|text| serde_json::from_str::<Stopping>(&text).ok());
    if ended && current.is_some_and(|current| current.stop == run.stop) {
        let _ = std::fs::remove_file(&file);
    }
    0
}

/// Whether a JBWhisper opened since has started a run of its own (another
/// stop token than the one being stopped).
fn newer_run(data_dir: &std::path::Path, stopping: &str) -> bool {
    std::fs::read_to_string(data_dir.join(RUN_FILE))
        .ok()
        .and_then(|text| serde_json::from_str::<RunFile>(&text).ok())
        .is_some_and(|run| !run.stop.is_empty() && run.stop != stopping)
}

/// JBWhisper is closing: stop the Kaggle worker it started.
pub fn stop_on_exit(app: &AppHandle) {
    let data = app.state::<AppState>().paths.data_dir.clone();
    tauri::async_runtime::block_on(stop_worker(&data));
    spawn_stop_helper(&data);
}

/// The worker's phase, for a window that opens later.
#[tauri::command]
pub async fn avatar_worker_status() -> Result<WorkerStatus> {
    Ok(status())
}

/// Start the Kaggle worker now (the window's Start button, after a stop).
#[tauri::command]
pub async fn start_avatar_worker(app: AppHandle) -> Result<WorkerStatus> {
    ensure_started(&app);
    Ok(status())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_is_taken_only_from_a_tunnel_line() {
        assert_eq!(
            worker_url("JBW_WORKER_URL=wss://abc-def.trycloudflare.com"),
            Some("wss://abc-def.trycloudflare.com".to_owned())
        );
        assert_eq!(worker_url("JBW_WORKER_URL=wss://evil.example.com"), None);
        assert_eq!(worker_url("JBW step 3/5"), None);
    }

    #[test]
    fn the_stop_helper_leaves_a_run_a_newer_jbwhisper_started() {
        let dir = std::env::temp_dir().join(format!("jbw-helper-{}", random_hex()));
        std::fs::create_dir_all(dir.join("avatar")).unwrap();
        assert!(!newer_run(&dir, "old"), "no run file: nothing newer");
        std::fs::write(
            dir.join(RUN_FILE),
            r#"{"kernel":"u/k","relay":"r","stop":"old"}"#,
        )
        .unwrap();
        assert!(!newer_run(&dir, "old"), "the run being stopped itself");
        std::fs::write(
            dir.join(RUN_FILE),
            r#"{"kernel":"u/k","relay":"r2","stop":"new"}"#,
        )
        .unwrap();
        assert!(newer_run(&dir, "old"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_cancel_line_is_the_one_the_notebook_reads() {
        // kernel.py ends the run on exactly "JBW_CANCEL <its stop token>".
        assert_eq!(cancel_line("abc"), "JBW_CANCEL abc");
        assert!(KERNEL.contains(r#"f"JBW_CANCEL {token}""#));
        let stopping: Stopping =
            serde_json::from_str(r#"{"kernel":"u/k","relay":"r","stop":"s"}"#).unwrap();
        assert!(stopping.url.is_empty(), "a queued run has no address yet");
    }

    #[test]
    fn a_relay_line_is_taken_once_even_when_ntfy_sends_it_again() {
        // ntfy answers `since=<id>` with the messages of that id's second too,
        // so the worker address came back on every poll (seen 2026-11-21).
        let mut since = "all".to_owned();
        let mut seen = std::collections::HashSet::new();
        let first = concat!(
            r#"{"id":"a1","event":"message","message":"JBW_WORKER_URL=wss://x.trycloudflare.com"}"#,
            "\n",
            r#"{"id":"a2","event":"message","message":"JBW step 5/5 running"}"#,
            "\n"
        );
        assert_eq!(new_relay_lines(first, &mut since, &mut seen).len(), 2);
        assert_eq!(since, "a2");
        let replay = concat!(
            r#"{"id":"a1","event":"message","message":"JBW_WORKER_URL=wss://x.trycloudflare.com"}"#,
            "\n",
            r#"{"event":"keepalive"}"#,
            "\n"
        );
        assert!(new_relay_lines(replay, &mut since, &mut seen).is_empty());
        let later = r#"{"id":"b1","event":"message","message":"JBW_WORKER_STOPPED"}"#;
        assert_eq!(
            new_relay_lines(later, &mut since, &mut seen),
            vec!["JBW_WORKER_STOPPED".to_owned()]
        );
    }

    #[test]
    fn the_notebook_carries_settings_and_code() {
        let text = notebook("me", "https://ntfy.sh/jbw-x", "secret");
        assert!(text.contains("os.environ[\"JBW_STOP_TOKEN\"] = \"secret\""));
        assert!(text.starts_with("import os\nos.environ[\"JBW_AVATAR_ID\"] = \"me\"\n"));
        assert!(text.contains("os.environ[\"JBW_RELAY\"] = \"https://ntfy.sh/jbw-x\""));
        assert!(
            text.contains("JBW_CODE = {\"")
                && text.contains("\"server.py\":\"")
                && text.contains("\"engines/musetalk_engine.py\":\"")
        );
        assert!(text.ends_with(KERNEL));
    }

    #[test]
    fn progress_lines_are_worded_for_people() {
        assert_eq!(
            progress("JBW step 2/5 MuseTalk"),
            Some("Kaggle worker: step 2/5 MuseTalk".to_owned())
        );
        assert_eq!(progress("unrelated"), None);
    }

    #[test]
    fn the_code_version_is_stable_and_follows_the_code() {
        assert_eq!(code_version(), code_version());
        assert_eq!(code_version().len(), 16);
        let old: RunFile = serde_json::from_str(r#"{"kernel":"u/k","relay":"r"}"#).unwrap();
        assert_ne!(
            old.code,
            code_version(),
            "a run from before versions has none"
        );
        assert!(old.stop.is_empty(), "and cannot be told to stop");
        assert_eq!(random_hex().len(), 32);
        assert_ne!(random_hex(), random_hex());
    }

    #[test]
    fn run_states() {
        assert!(is_live("RUNNING") && is_live("QUEUED"));
        assert!(has_ended("COMPLETE") && has_ended("CANCEL_ACKNOWLEDGED") && has_ended("ERROR"));
        assert!(!has_ended("RUNNING"));
        assert_eq!(
            status_word(""),
            "QUEUED",
            "Kaggle leaves the default value out"
        );
        assert_eq!(status_word("running"), "RUNNING");
        assert!(is_live(&status_word("")));
    }
}
