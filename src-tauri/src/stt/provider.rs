//! The transcription provider abstraction.
//!
//! A provider owns a *persistent* connection. Uploading a temporary WAV for
//! every utterance would add seconds of latency to a loop that has a few
//! hundred milliseconds to work with, so the contract here is a socket that
//! stays open and streams both ways.
//!
//! Providers declare the sample rate they want; the manager resamples to it.
//! That keeps the audio pipeline free to run at whatever rate suits capture
//! rather than at whatever rate a particular vendor happens to require.

use async_trait::async_trait;
use tokio::sync::broadcast;

use crate::audio::AudioSource;
use crate::error::Result;
use crate::stt::events::TranscriptEvent;

/// Everything a provider needs to open one session.
#[derive(Debug, Clone)]
pub struct SessionRequest {
    pub source: AudioSource,
    /// The transcription model, e.g. `gpt-live-transcribe`.
    pub model: String,
    pub api_key: String,
    pub base_url: String,
    /// BCP-47 hint. `None` lets the provider detect.
    pub language: Option<String>,
    /// Domain vocabulary that improves recognition of names and acronyms.
    pub prompt: Option<String>,
    /// Rate the manager will deliver audio at, matching [`Provider::sample_rate`].
    pub sample_rate: u32,
    /// Milliseconds of silence the provider should treat as end of utterance.
    pub silence_duration_ms: u32,
}

impl SessionRequest {
    /// Redacted form, safe for logs and the outbound inspector.
    pub fn describe(&self) -> String {
        format!(
            "source={} model={} base_url={} language={}",
            self.source,
            self.model,
            self.base_url,
            self.language.as_deref().unwrap_or("auto")
        )
    }
}

#[async_trait]
pub trait Provider: Send + Sync + std::fmt::Debug {
    /// Stable identifier, matching the configuration's provider name.
    fn name(&self) -> &'static str;

    /// Sample rate this provider expects, in Hz.
    fn sample_rate(&self) -> u32;

    /// Open a persistent session. Returns once the connection is usable.
    async fn connect(&self, request: SessionRequest) -> Result<Box<dyn Session>>;
}

#[async_trait]
pub trait Session: Send + Sync {
    /// Hand over 16-bit PCM at the provider's sample rate.
    ///
    /// Must not block or await the network: the caller is draining a broadcast
    /// channel shared with the recorder and the meters.
    fn send_audio(&self, pcm16: &[u8]) -> Result<()>;

    /// Close the current utterance, asking the provider to finalise it.
    ///
    /// The live transcription model does its own endpointing and refuses a
    /// `turn_detection` configuration, so the caller decides where an utterance
    /// ends — which is what local VAD is for.
    fn commit(&self) -> Result<()>;

    fn events(&self) -> broadcast::Receiver<TranscriptEvent>;

    /// Close the connection and stop the background task.
    async fn close(&self);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_description_never_contains_the_key() {
        let request = SessionRequest {
            source: AudioSource::System,
            model: "gpt-live-transcribe".into(),
            api_key: "sk-do-not-log-me".into(),
            base_url: "https://api.openai.com/v1".into(),
            language: Some("en".into()),
            prompt: None,
            sample_rate: 24_000,
            silence_duration_ms: 500,
        };

        let described = request.describe();
        assert!(!described.contains("sk-do-not-log-me"));
        assert!(described.contains("gpt-live-transcribe"));
        assert!(described.contains("system"));
    }

    #[test]
    fn an_unset_language_is_described_as_automatic() {
        let request = SessionRequest {
            source: AudioSource::Microphone,
            model: "m".into(),
            api_key: String::new(),
            base_url: String::new(),
            language: None,
            prompt: None,
            sample_rate: 24_000,
            silence_duration_ms: 500,
        };
        assert!(request.describe().contains("language=auto"));
    }
}
