//! The one-shot loopback listener that catches the browser's redirect.
//!
//! It exists only while a sign-in is pending, binds `127.0.0.1` and nothing
//! else, answers exactly two paths, and is consumed by the first callback it
//! receives. Every one of those is load-bearing:
//!
//! * `127.0.0.1` rather than `0.0.0.0`, so nothing off this machine can reach
//!   it, and rather than `localhost`, so no name resolution decides which
//!   interface that means.
//! * Three fixed ports rather than a wildcard, because Keycloak matches redirect
//!   URIs exactly and a port wildcard is precisely what would let another
//!   process on this machine register itself as the callback.
//! * A single use, so replaying the callback URL out of browser history cannot
//!   drive a second exchange.
//! * A completion page with no scripts, no external resources and no reflected
//!   parameters, so the authorization code cannot leak through a referrer
//!   header, the browser's history, or an injected script.

use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::error::{AppError, Result};

/// The ports registered as redirect URIs, tried in order.
pub const PORTS: [u16; 3] = [7845, 7846, 7847];

const CALLBACK_PATH: &str = "/oauth/callback";
const DONE_PATH: &str = "/done";

/// What came back on the redirect. Exactly one of `code` or `error` is set.
#[derive(Clone, PartialEq, Eq)]
pub struct Callback {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
}

/// Presence, never value — the authorization code is the one thing on this
/// struct worth stealing, and a derived `Debug` would print it.
impl std::fmt::Debug for Callback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Callback")
            .field("code", &self.code.as_ref().map(|_| "<redacted>"))
            .field("state", &self.state.as_ref().map(|_| "<redacted>"))
            // The provider's error slug is a fixed OAuth token like
            // `access_denied`, and knowing which one arrived is the whole
            // value of a log line here.
            .field("error", &self.error)
            .finish()
    }
}

/// A bound, listening, single-use callback server.
#[derive(Debug)]
pub struct Loopback {
    redirect_uri: String,
    result: oneshot::Receiver<Callback>,
    /// `None` once the callback has arrived and the task has been left to serve
    /// the completion page on its own. See [`Self::wait`].
    task: Option<JoinHandle<()>>,
}

impl Loopback {
    /// Bind the first available registered port.
    pub async fn bind() -> Result<Self> {
        Self::bind_on(&PORTS).await
    }

    /// Bind the first port in `ports` that is free.
    ///
    /// Separate from [`Self::bind`] so tests can ask for an ephemeral port
    /// instead of fighting over the real ones with whatever else is running.
    pub async fn bind_on(ports: &[u16]) -> Result<Self> {
        let mut listener = None;
        for port in ports {
            // A port already in use is ordinary — try the next one. Only
            // running out of all of them is a failure worth reporting.
            if let Ok(bound) = TcpListener::bind(("127.0.0.1", *port)).await {
                listener = Some(bound);
                break;
            }
        }

        let listener = listener.ok_or_else(|| {
            // Deliberately actionable: this is the one failure whose cause is
            // entirely outside the app, so the message has to name it.
            AppError::internal(
                "Another program is using the ports this app needs to complete sign-in. Close it, or restart your computer, and try again.",
            )
        })?;

        let port = listener
            .local_addr()
            .map_err(|error| {
                AppError::internal(format!("could not read the local address: {error}"))
            })?
            .port();
        let redirect_uri = format!("http://127.0.0.1:{port}{CALLBACK_PATH}");

        let (sender, result) = oneshot::channel();
        let task = Some(tokio::spawn(serve(listener, sender)));

        Ok(Self {
            redirect_uri,
            result,
            task,
        })
    }

    /// The exact redirect URI to send on the authorization request.
    pub fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    /// Wait for the browser, giving up after `ttl`.
    ///
    /// On success the serve task is **detached rather than aborted**: the
    /// browser has just been redirected to the completion page and still has to
    /// fetch it. The task ends itself after a short grace window, so nothing
    /// leaks. Every other outcome aborts it immediately and frees the port.
    pub async fn wait(&mut self, ttl: Duration) -> Result<Callback> {
        let outcome = tokio::time::timeout(ttl, &mut self.result).await;

        match outcome {
            Ok(Ok(callback)) => {
                self.task.take();
                Ok(callback)
            }
            // The task ended without sending: it only does that on an
            // unrecoverable accept error.
            Ok(Err(_)) => {
                self.abort();
                Err(AppError::internal(
                    "Sign-in wasn't completed. Click Sign in to try again.",
                ))
            }
            Err(_) => {
                self.abort();
                Err(AppError::cancelled(
                    "Sign-in wasn't completed. Click Sign in to try again.",
                ))
            }
        }
    }

    fn abort(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }

    /// Give up now, releasing the port.
    ///
    /// A sign-in that can only be escaped by killing the process is a bug, so
    /// the UI's Cancel button lands here.
    pub fn cancel(self) {
        drop(self);
    }
}

/// Releasing the port is tied to the value's lifetime rather than to any
/// particular exit path.
///
/// The sign-in flow runs as a task that the Cancel button aborts, and an
/// aborted task unwinds without running any of the code after its await points
/// — so a listener that were only stopped by an explicit call would survive
/// every cancellation and leak a port. Doing it in `Drop` makes that
/// impossible.
impl Drop for Loopback {
    fn drop(&mut self) {
        self.abort();
    }
}

/// How long to keep answering after the callback has been captured.
///
/// The callback is answered with a 303 to `/done`, which means the browser
/// still has one request to make — and it makes it to this same listener.
/// Shutting down the instant the code arrives wins the race against the
/// browser every time, so every successful sign-in ended on the browser's own
/// connection-refused page instead of the completion page. The session was
/// fine; it just looked like a failure at the exact moment it succeeded.
///
/// Ten seconds is far more than one loopback request needs and still bounded.
const COMPLETION_GRACE: Duration = Duration::from_secs(10);

/// Accept connections until one of them is the callback, then briefly after.
async fn serve(listener: TcpListener, sender: oneshot::Sender<Callback>) {
    let mut sender = Some(sender);

    loop {
        let Ok((stream, _)) = listener.accept().await else {
            // A broken listener cannot recover; dropping the sender wakes the
            // waiter with the "not completed" message.
            return;
        };

        // Browsers open speculative connections and ask for /favicon.ico, so a
        // connection that is not the callback is ordinary and must not end the
        // listener.
        if let Some(callback) = handle(stream).await {
            if let Some(sender) = sender.take() {
                let _ = sender.send(callback);
            }

            // Serve the completion page, then stop. The transaction is already
            // consumed, so nothing here can drive a second exchange — this only
            // answers the redirect the browser was just given.
            let deadline = tokio::time::Instant::now() + COMPLETION_GRACE;
            while let Ok(Ok((stream, _))) =
                tokio::time::timeout_at(deadline, listener.accept()).await
            {
                let _ = handle(stream).await;
            }
            return;
        }
    }
}

/// Read one request, answer it, and report a callback if that is what it was.
async fn handle(mut stream: TcpStream) -> Option<Callback> {
    let mut buffer = vec![0_u8; 8192];
    let mut filled = 0;

    // The request line is all this needs, and it arrives in the first packet.
    // Reading until the headers end keeps the browser from seeing a reset.
    loop {
        let read = stream.read(&mut buffer[filled..]).await.ok()?;
        if read == 0 {
            break;
        }
        filled += read;
        if buffer[..filled]
            .windows(4)
            .any(|window| window == b"\r\n\r\n")
            || filled == buffer.len()
        {
            break;
        }
    }

    let request = String::from_utf8_lossy(&buffer[..filled]);
    let target = request
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))?;

    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (target, None),
    };

    match path {
        CALLBACK_PATH => {
            let callback = parse_callback(query.unwrap_or_default());
            // 303 to a parameter-free page: the address bar, the history entry
            // and any referrer the browser sends onward all lose the code.
            respond(
                &mut stream,
                "303 See Other",
                &format!("Location: {DONE_PATH}\r\n"),
                "",
            )
            .await;
            Some(callback)
        }
        DONE_PATH => {
            respond(
                &mut stream,
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                DONE_PAGE,
            )
            .await;
            None
        }
        _ => {
            respond(
                &mut stream,
                "404 Not Found",
                "Content-Type: text/plain\r\n",
                "Not found",
            )
            .await;
            None
        }
    }
}

fn parse_callback(query: &str) -> Callback {
    let mut code = None;
    let mut state = None;
    let mut error = None;

    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        let value = percent_decode(value);
        match key {
            "code" => code = Some(value),
            "state" => state = Some(value),
            // `error_description` is provider-controlled text; it is read for
            // nothing and never shown, because the app chooses its own wording.
            "error" => error = Some(value),
            _ => {}
        }
    }

    Callback { code, state, error }
}

/// Enough of a percent-decoder for the values a redirect carries.
fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;

    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok();
                if let Some(byte) = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                    out.push(byte);
                    index += 3;
                } else {
                    // Not a real escape — keep the '%' and carry on, so a
                    // trailing "100%" survives rather than eating the rest.
                    out.push(bytes[index]);
                    index += 1;
                }
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }

    String::from_utf8_lossy(&out).into_owned()
}

async fn respond(stream: &mut TcpStream, status: &str, headers: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\n\
         {headers}\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         Referrer-Policy: no-referrer\r\n\
         Connection: close\r\n\
         \r\n\
         {body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.flush().await;
}

/// Static, parameter-free, script-free. Nothing here can leak anything.
const DONE_PAGE: &str = r##"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Signed in to JBWhisper</title>
<style>
 body{font-family:Archivo,'Segoe UI',system-ui,sans-serif;background:#f6f5f3;color:#121211;
      display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0}
 main{padding:2.5rem 2.25rem;max-width:30rem;background:#fff;border:1px solid #e7e4df;
      border-radius:16px;box-shadow:0 1px 2px rgba(20,18,16,.04)}
 .mark{display:block;width:40px;height:40px;margin-bottom:1.5rem}
 h1{margin:0 0 .5rem;font-weight:800;letter-spacing:-.035em;font-size:1.9rem;line-height:1.1}
 p{margin:0;color:#56544f;line-height:1.6}
</style></head><body><main>
<svg class="mark" viewBox="0 0 32 32" aria-hidden="true"><rect width="32" height="32" rx="8" fill="#121211"/><path fill="#fff" d="M11.2 6.6h3.3v9.3c0 2.6-1.5 3.9-4 3.9-.9 0-1.7-.15-2.4-.45l.4-2.6c.45.18.9.27 1.35.27.9 0 1.35-.5 1.35-1.6z"/><path fill="#fff" fill-rule="evenodd" d="M16.4 6.6h5.2c2.6 0 4.1 1.2 4.1 3.2 0 1.3-.7 2.3-1.9 2.7 1.5.4 2.4 1.5 2.4 3.1 0 2.3-1.7 3.9-4.6 3.9h-5.2zM19.7 9.2v3h1.5c1 0 1.5-.5 1.5-1.5s-.5-1.5-1.5-1.5zM19.7 14.6v3.3h1.8c1.1 0 1.7-.55 1.7-1.65s-.6-1.65-1.7-1.65z"/><path fill="none" stroke="#e8543f" stroke-width="2.4" stroke-linecap="round" d="M5.5 25.6q2.6-2.8 5.2 0t5.3 0 5.3 0 5.2 0"/></svg>
<h1>You're signed in</h1>
<p>You can close this tab and go back to JBWhisper.</p>
</main></body></html>"##;

#[cfg(test)]
mod tests {
    use super::*;

    /// Drive the listener the way a browser would.
    async fn request(port: u16, target: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connects");
        stream
            .write_all(format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes())
            .await
            .expect("writes");
        let mut response = String::new();
        stream.read_to_string(&mut response).await.expect("reads");
        response
    }

    fn port_of(loopback: &Loopback) -> u16 {
        loopback
            .redirect_uri()
            .rsplit(':')
            .next()
            .and_then(|tail| tail.split('/').next())
            .and_then(|port| port.parse().ok())
            .expect("a port in the redirect uri")
    }

    #[tokio::test]
    async fn redirect_uri_names_loopback_and_the_callback_path() {
        let loopback = Loopback::bind_on(&[0]).await.expect("binds");
        assert!(loopback.redirect_uri().starts_with("http://127.0.0.1:"));
        assert!(loopback.redirect_uri().ends_with("/oauth/callback"));
        loopback.cancel();
    }

    #[tokio::test]
    async fn a_callback_yields_its_code_and_state() {
        let loopback = Loopback::bind_on(&[0]).await.expect("binds");
        let port = port_of(&loopback);

        let waiter = tokio::spawn(async move {
            let mut loopback = loopback;
            loopback.wait(Duration::from_secs(5)).await
        });
        let response = request(port, "/oauth/callback?code=the-code&state=the-state").await;

        // The browser is bounced to a page with no parameters on it.
        assert!(response.starts_with("HTTP/1.1 303"));
        assert!(response.contains("Location: /done"));
        assert!(!response.contains("the-code"));

        let callback = waiter.await.expect("joins").expect("callback");
        assert_eq!(callback.code.as_deref(), Some("the-code"));
        assert_eq!(callback.state.as_deref(), Some("the-state"));
        assert_eq!(callback.error, None);
    }

    #[tokio::test]
    async fn a_provider_error_is_reported_rather_than_treated_as_success() {
        let loopback = Loopback::bind_on(&[0]).await.expect("binds");
        let port = port_of(&loopback);

        let waiter = tokio::spawn(async move {
            let mut loopback = loopback;
            loopback.wait(Duration::from_secs(5)).await
        });
        request(port, "/oauth/callback?error=access_denied&state=s").await;

        let callback = waiter.await.expect("joins").expect("callback");
        assert_eq!(callback.error.as_deref(), Some("access_denied"));
        assert_eq!(callback.code, None);
    }

    /// Browsers ask for /favicon.ico. That must not end the sign-in.
    #[tokio::test]
    async fn unrelated_paths_404_and_the_listener_keeps_waiting() {
        let loopback = Loopback::bind_on(&[0]).await.expect("binds");
        let port = port_of(&loopback);

        let waiter = tokio::spawn(async move {
            let mut loopback = loopback;
            loopback.wait(Duration::from_secs(5)).await
        });

        let response = request(port, "/favicon.ico").await;
        assert!(response.starts_with("HTTP/1.1 404"));

        let callback = request(port, "/oauth/callback?code=still-works&state=s").await;
        assert!(callback.starts_with("HTTP/1.1 303"));

        let callback = waiter.await.expect("joins").expect("callback");
        assert_eq!(callback.code.as_deref(), Some("still-works"));
    }

    #[tokio::test]
    async fn the_completion_page_is_static_and_carries_nothing() {
        let loopback = Loopback::bind_on(&[0]).await.expect("binds");
        let port = port_of(&loopback);
        let waiter = tokio::spawn(async move {
            let mut loopback = loopback;
            loopback.wait(Duration::from_secs(5)).await
        });

        let response = request(port, "/done").await;
        assert!(response.starts_with("HTTP/1.1 200"));
        assert!(response.contains("You're signed in"));
        assert!(
            !response.contains("<script"),
            "no scripts on the completion page"
        );
        assert!(response.contains("Referrer-Policy: no-referrer"));

        request(port, "/oauth/callback?code=c&state=s").await;
        let _ = waiter.await;
    }

    /// The browser is 303'd to /done and has to be able to fetch it.
    ///
    /// Shutting down the moment the code arrives beat the browser every time,
    /// so a successful sign-in ended on a connection-refused page.
    #[tokio::test]
    async fn the_completion_page_is_still_served_after_the_callback() {
        let loopback = Loopback::bind_on(&[0]).await.expect("binds");
        let port = port_of(&loopback);

        let waiter = tokio::spawn(async move {
            let mut loopback = loopback;
            let callback = loopback.wait(Duration::from_secs(5)).await;
            // Hold nothing: dropping here is what a real caller does, and the
            // detached task must survive it.
            drop(loopback);
            callback
        });

        let redirect = request(port, "/oauth/callback?code=c&state=s").await;
        assert!(redirect.contains("Location: /done"));

        let callback = waiter.await.expect("joins").expect("callback");
        assert_eq!(callback.code.as_deref(), Some("c"));

        // Exactly what the browser does next.
        let done = request(port, "/done").await;
        assert!(
            done.starts_with("HTTP/1.1 200"),
            "got: {}",
            &done[..done.len().min(40)]
        );
        assert!(done.contains("You're signed in"));
    }

    #[tokio::test]
    async fn the_port_is_released_when_the_sign_in_is_cancelled() {
        let loopback = Loopback::bind_on(&[0]).await.expect("binds");
        let port = port_of(&loopback);
        loopback.cancel();

        // The abort has to land before the port frees up.
        tokio::task::yield_now().await;
        tokio::time::sleep(Duration::from_millis(50)).await;

        TcpListener::bind(("127.0.0.1", port))
            .await
            .expect("the port is free again");
    }

    #[tokio::test]
    async fn waiting_past_the_deadline_gives_up_rather_than_hanging() {
        let loopback = Loopback::bind_on(&[0]).await.expect("binds");
        let mut loopback = loopback;
        let error = loopback
            .wait(Duration::from_millis(80))
            .await
            .expect_err("times out");
        assert!(error.is_cancelled());
    }

    #[test]
    fn percent_decoding_handles_what_a_redirect_actually_carries() {
        assert_eq!(percent_decode("plain"), "plain");
        assert_eq!(percent_decode("a%2Bb"), "a+b");
        assert_eq!(percent_decode("a+b"), "a b");
        assert_eq!(percent_decode("%E2%9C%93"), "✓");
        // Truncated escapes must not panic or eat the rest of the value.
        assert_eq!(percent_decode("100%"), "100%");
    }
}
