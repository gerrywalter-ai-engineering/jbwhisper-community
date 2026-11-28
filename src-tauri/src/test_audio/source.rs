use std::fs;
use std::path::Path;

use crate::error::{AppError, Result};

#[derive(Debug, Clone, PartialEq)]
pub struct WavTrack {
    pub sample_rate: u32,
    pub samples: Vec<f32>,
}

impl WavTrack {
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).map_err(|source| AppError::io(path, source))?;
        parse_pcm16_mono_wav(&bytes)
    }

    pub fn slice_ms(&self, start_ms: u32, end_ms: u32) -> &[f32] {
        let start = samples_for_ms(start_ms, self.sample_rate).min(self.samples.len());
        let end = samples_for_ms(end_ms, self.sample_rate).min(self.samples.len());
        &self.samples[start.min(end)..end]
    }
}

fn parse_pcm16_mono_wav(bytes: &[u8]) -> Result<WavTrack> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(AppError::validation("fixture WAV must be RIFF/WAVE"));
    }

    let mut offset: usize = 12;
    let mut format = None;
    let mut data = None;
    while offset.saturating_add(8) <= bytes.len() {
        let id = &bytes[offset..offset + 4];
        let len = u32::from_le_bytes(
            bytes[offset + 4..offset + 8]
                .try_into()
                .expect("chunk length has four bytes"),
        ) as usize;
        let start = offset + 8;
        let end = start.saturating_add(len);
        if end > bytes.len() {
            return Err(AppError::validation("fixture WAV chunk extends past EOF"));
        }
        match id {
            b"fmt " => format = Some(parse_format(&bytes[start..end])?),
            b"data" => data = Some(&bytes[start..end]),
            _ => {}
        }
        offset = end + (len % 2);
    }

    let format = format.ok_or_else(|| AppError::validation("fixture WAV missing fmt chunk"))?;
    let data = data.ok_or_else(|| AppError::validation("fixture WAV missing data chunk"))?;
    if format.audio_format != 1 || format.channels != 1 || format.bits_per_sample != 16 {
        return Err(AppError::validation(
            "fixture WAV must be mono signed PCM16 audio",
        ));
    }
    if data.len() % 2 != 0 {
        return Err(AppError::validation(
            "fixture WAV PCM16 data has an odd byte count",
        ));
    }
    let samples = data
        .chunks_exact(2)
        .map(|sample| f32::from(i16::from_le_bytes([sample[0], sample[1]])) / 32768.0)
        .collect();
    Ok(WavTrack {
        sample_rate: format.sample_rate,
        samples,
    })
}

#[derive(Debug, Clone, Copy)]
struct WavFormat {
    audio_format: u16,
    channels: u16,
    sample_rate: u32,
    bits_per_sample: u16,
}

fn parse_format(bytes: &[u8]) -> Result<WavFormat> {
    if bytes.len() < 16 {
        return Err(AppError::validation("fixture WAV fmt chunk is too short"));
    }
    Ok(WavFormat {
        audio_format: u16::from_le_bytes(bytes[0..2].try_into().expect("format tag")),
        channels: u16::from_le_bytes(bytes[2..4].try_into().expect("channels")),
        sample_rate: u32::from_le_bytes(bytes[4..8].try_into().expect("sample rate")),
        bits_per_sample: u16::from_le_bytes(bytes[14..16].try_into().expect("bits per sample")),
    })
}

fn samples_for_ms(ms: u32, sample_rate: u32) -> usize {
    (u64::from(ms) * u64::from(sample_rate) / 1_000)
        .try_into()
        .unwrap_or(usize::MAX)
}
