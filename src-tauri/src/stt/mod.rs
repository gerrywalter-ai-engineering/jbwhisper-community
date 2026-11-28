//! Realtime transcription.
//!
//! ```text
//!  audio frames ─► resample to the provider's rate ─► batch ─► PCM16
//!                                                               │
//!                                              persistent WebSocket
//!                                                               │
//!                            partials ─► ticker      finals ─► transcript
//! ```
//!
//! The connection stays open for the whole session. Uploading a temporary WAV
//! per utterance would add seconds to a loop that has a few hundred
//! milliseconds, so the provider contract is a socket, not a request.
//!
//! Every transcript is real inference. When a socket dies the manager
//! reconnects with backoff and tries the role's fallback model; when everything
//! fails it reports a failure and the ticker says so. There is no offline path
//! and no sample text.

pub mod events;
pub mod manager;
pub mod openai;
pub mod openrouter;
pub mod provider;
pub mod transcript;

pub use events::{SessionState, TranscriptEvent, TranscriptFinal, TranscriptPartial};
pub use manager::{TranscriptionManager, TranscriptionTelemetry};
pub use transcript::{LiveLine, TranscriptSegment, TranscriptStore};

/// Choose the TLS crypto backend, once, before any socket is opened.
///
/// `rustls` 0.23 refuses to guess when its feature flags do not name exactly
/// one provider, and panics on first use rather than failing gracefully. The
/// WebSocket dependency enables rustls without selecting a backend, so left
/// alone every outbound TLS connection would abort the thread that made it —
/// which is to say, all of them.
///
/// Idempotent, so tests and the application can both call it.
pub fn install_crypto_provider() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // An error means another provider is already installed, which is fine.
        if rustls::crypto::ring::default_provider()
            .install_default()
            .is_err()
        {
            tracing::debug!("a TLS crypto provider was already installed");
        }
    });
}
