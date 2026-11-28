use std::collections::BTreeMap;
use std::path::Path;

use crate::audio::AudioSource;
use crate::error::{AppError, Result};

use super::manifest::{EchoSpec, FixtureEvent, FixtureManifest};
use super::source::WavTrack;

#[derive(Debug, Clone, PartialEq)]
pub struct MixedSource {
    pub source: AudioSource,
    pub sample_rate: u32,
    pub samples: Vec<f32>,
}

#[derive(Debug)]
pub struct TimelineMixer {
    manifest: FixtureManifest,
    tracks: BTreeMap<String, WavTrack>,
}

impl TimelineMixer {
    pub fn load(root: &Path) -> Result<Self> {
        let manifest = FixtureManifest::load(root)?;
        let mut tracks = BTreeMap::new();
        for speaker in &manifest.speakers {
            let track = WavTrack::load(&root.join(&speaker.input))?;
            if track.sample_rate != manifest.sample_rate {
                return Err(AppError::validation(format!(
                    "speaker `{}` sample rate {} does not match manifest {}",
                    speaker.id, track.sample_rate, manifest.sample_rate
                )));
            }
            tracks.insert(speaker.id.clone(), track);
        }
        Ok(Self { manifest, tracks })
    }

    pub fn manifest(&self) -> &FixtureManifest {
        &self.manifest
    }

    pub fn mix_sources(&self) -> Result<Vec<MixedSource>> {
        let sample_rate = self.manifest.sample_rate;
        let len = samples_for_ms(self.manifest.duration_ms, sample_rate);
        let mut by_source = AudioSource::ALL
            .iter()
            .map(|source| (*source, vec![0.0; len]))
            .collect::<BTreeMap<_, _>>();

        for event in &self.manifest.events {
            self.mix_event(event, &mut by_source)?;
        }
        for echo in &self.manifest.echoes {
            self.mix_echo(echo, &mut by_source)?;
        }

        Ok(by_source
            .into_iter()
            .map(|(source, samples)| MixedSource {
                source,
                sample_rate,
                samples,
            })
            .collect())
    }

    fn mix_event(
        &self,
        event: &FixtureEvent,
        by_source: &mut BTreeMap<AudioSource, Vec<f32>>,
    ) -> Result<()> {
        let track = self.track_for(&event.speaker)?;
        let slice = track.slice_ms(event.start_ms, event.end_ms);
        let start = samples_for_ms(event.start_ms, self.manifest.sample_rate);
        mix_slice(
            by_source
                .get_mut(&event.source)
                .expect("all audio sources are initialized"),
            start,
            slice,
            1.0,
        );
        Ok(())
    }

    fn mix_echo(
        &self,
        echo: &EchoSpec,
        by_source: &mut BTreeMap<AudioSource, Vec<f32>>,
    ) -> Result<()> {
        let event = self.manifest.event(&echo.event).ok_or_else(|| {
            AppError::validation(format!(
                "fixture echo `{}` references unknown event `{}`",
                echo.id, echo.event
            ))
        })?;
        let track = self.track_for(&event.speaker)?;
        let slice = track.slice_ms(echo.start_ms, echo.end_ms);
        let start = samples_for_ms(echo.start_ms, self.manifest.sample_rate);
        mix_slice(
            by_source
                .get_mut(&echo.source)
                .expect("all audio sources are initialized"),
            start,
            slice,
            gain_to_amplitude(echo.gain_db),
        );
        Ok(())
    }

    fn track_for(&self, speaker_id: &str) -> Result<&WavTrack> {
        self.tracks.get(speaker_id).ok_or_else(|| {
            AppError::validation(format!(
                "fixture speaker `{speaker_id}` has no loaded track"
            ))
        })
    }
}

fn mix_slice(target: &mut [f32], start: usize, source: &[f32], gain: f32) {
    if start >= target.len() {
        return;
    }
    for (target, source) in target[start..].iter_mut().zip(source) {
        *target = (*target + (*source * gain)).clamp(-1.0, 1.0);
    }
}

fn gain_to_amplitude(gain_db: f32) -> f32 {
    10f32.powf(gain_db / 20.0)
}

fn samples_for_ms(ms: u32, sample_rate: u32) -> usize {
    (u64::from(ms) * u64::from(sample_rate) / 1_000)
        .try_into()
        .unwrap_or(usize::MAX)
}
