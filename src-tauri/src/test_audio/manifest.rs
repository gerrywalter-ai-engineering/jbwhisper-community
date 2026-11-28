use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use ring::digest::{digest, SHA256};
use serde::Deserialize;

use crate::audio::AudioSource;
use crate::error::{AppError, Result};
use crate::speaker::SpeakerRole;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FixtureManifest {
    #[serde(rename = "$schema")]
    pub schema: String,
    pub schema_version: String,
    pub fixture_id: String,
    pub seed: u64,
    pub sample_rate: u32,
    pub duration_ms: u32,
    pub clock: String,
    pub speakers: Vec<FixtureSpeaker>,
    pub events: Vec<FixtureEvent>,
    pub echoes: Vec<EchoSpec>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FixtureSpeaker {
    pub id: String,
    pub display_name: String,
    pub role: SpeakerRole,
    pub input: PathBuf,
    pub sha256: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FixtureEvent {
    pub id: String,
    pub speaker: String,
    pub source: AudioSource,
    pub start_ms: u32,
    pub end_ms: u32,
    pub text: String,
    pub labels: Vec<String>,
    pub interrupts: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EchoSpec {
    pub id: String,
    pub event: String,
    pub source: AudioSource,
    pub start_ms: u32,
    pub end_ms: u32,
    pub gain_db: f32,
}

impl FixtureManifest {
    pub fn load(root: &Path) -> Result<Self> {
        let path = root.join("manifest.json");
        let text = fs::read_to_string(&path).map_err(|source| AppError::io(&path, source))?;
        let manifest: Self = serde_json::from_str(&text)
            .map_err(|error| AppError::validation(format!("invalid fixture manifest: {error}")))?;
        manifest.validate(root)?;
        Ok(manifest)
    }

    pub fn speaker(&self, speaker_id: &str) -> Option<&FixtureSpeaker> {
        self.speakers
            .iter()
            .find(|speaker| speaker.id == speaker_id)
    }

    pub fn event(&self, event_id: &str) -> Option<&FixtureEvent> {
        self.events.iter().find(|event| event.id == event_id)
    }

    pub fn validate(&self, root: &Path) -> Result<()> {
        if self.schema_version.trim().is_empty() || self.fixture_id.trim().is_empty() {
            return Err(AppError::validation(
                "fixture manifest requires schemaVersion and fixtureId",
            ));
        }
        if self.sample_rate == 0 || self.duration_ms == 0 {
            return Err(AppError::validation(
                "fixture manifest requires positive sampleRate and durationMs",
            ));
        }
        for speaker in &self.speakers {
            if speaker.id.trim().is_empty() {
                return Err(AppError::validation("fixture speaker id must not be empty"));
            }
            let path = root.join(&speaker.input);
            let bytes = fs::read(&path).map_err(|source| AppError::io(&path, source))?;
            let actual = hex_digest(&bytes);
            if !speaker.sha256.eq_ignore_ascii_case(&actual) {
                return Err(AppError::validation(format!(
                    "fixture speaker `{}` hash mismatch: expected {}, got {}",
                    speaker.id, speaker.sha256, actual
                )));
            }
        }
        for event in &self.events {
            if self.speaker(&event.speaker).is_none() {
                return Err(AppError::validation(format!(
                    "fixture event `{}` references unknown speaker `{}`",
                    event.id, event.speaker
                )));
            }
            if event.start_ms >= event.end_ms || event.end_ms > self.duration_ms {
                return Err(AppError::validation(format!(
                    "fixture event `{}` has invalid timing",
                    event.id
                )));
            }
        }
        for echo in &self.echoes {
            if self.event(&echo.event).is_none() {
                return Err(AppError::validation(format!(
                    "fixture echo `{}` references unknown event `{}`",
                    echo.id, echo.event
                )));
            }
            if echo.start_ms >= echo.end_ms || echo.end_ms > self.duration_ms {
                return Err(AppError::validation(format!(
                    "fixture echo `{}` has invalid timing",
                    echo.id
                )));
            }
        }
        Ok(())
    }
}

fn hex_digest(bytes: &[u8]) -> String {
    digest(&SHA256, bytes)
        .as_ref()
        .iter()
        .fold(String::new(), |mut output, byte| {
            write!(&mut output, "{byte:02x}").expect("writing to a string cannot fail");
            output
        })
}
