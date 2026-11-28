//! Playing GPT-Live's voice on an output device.
//!
//! Only training uses this. In an interview GPT-Live's audio is never played —
//! the candidate reads the answer; a voice from their speakers would be heard
//! on the call. In training it is the point: the simulated interviewer is played
//! into an output endpoint, and the ordinary loopback capture hears it as system
//! audio, exactly as `interview-sim` does with recorded files.
//!
//! cpal streams are not `Send` on every backend, so the stream lives on its own
//! thread for its whole life and the rest of the application only touches a
//! queue.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use cpal::traits::{DeviceTrait, StreamTrait};

use crate::audio::devices::{self, DeviceDirection};
use crate::error::{AppError, Result};
use crate::live::protocol::SAMPLE_RATE;

/// Thirty seconds of queued speech at most; beyond that playback has fallen
/// hopelessly behind and the oldest audio goes.
const MAX_QUEUED_SAMPLES: usize = SAMPLE_RATE as usize * 30;

#[derive(Debug)]
pub struct Player {
    queue: Arc<Mutex<VecDeque<f32>>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Player {
    /// Open `device` (or the default output) and start playing silence.
    pub fn open(device: Option<&str>) -> Result<Self> {
        let queue = Arc::new(Mutex::new(VecDeque::<f32>::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();

        let device_name = device.map(str::to_owned);
        let thread_queue = Arc::clone(&queue);
        let thread_stop = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("live-playback".into())
            .spawn(move || {
                let stream = match build_stream(device_name.as_deref(), thread_queue) {
                    Ok(stream) => stream,
                    Err(error) => {
                        let _ = ready_tx.send(Err(error));
                        return;
                    }
                };
                let _ = ready_tx.send(Ok(()));
                while !thread_stop.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(50));
                }
                drop(stream);
            })
            .map_err(|error| AppError::internal(format!("could not start playback: {error}")))?;

        ready_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| AppError::internal("the output device did not open in time"))??;

        Ok(Self {
            queue,
            stop,
            thread: Some(thread),
        })
    }

    /// Queue PCM16 little-endian at [`SAMPLE_RATE`].
    pub fn push_pcm16(&self, pcm16: &[u8]) {
        let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        queue.extend(pcm16_to_f32(pcm16));
        let excess = queue.len().saturating_sub(MAX_QUEUED_SAMPLES);
        queue.drain(..excess);
    }

    /// Drop anything not yet played.
    pub fn clear(&self) {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub fn pcm16_to_f32(pcm16: &[u8]) -> impl Iterator<Item = f32> + '_ {
    pcm16
        .chunks_exact(2)
        .map(|pair| f32::from(i16::from_le_bytes([pair[0], pair[1]])) / 32_768.0)
}

fn build_stream(device: Option<&str>, queue: Arc<Mutex<VecDeque<f32>>>) -> Result<cpal::Stream> {
    let device = devices::resolve(DeviceDirection::Output, device)?;
    let supported = device
        .default_output_config()
        .map_err(|error| AppError::internal(format!("no output configuration: {error}")))?;
    let config: cpal::StreamConfig = supported.config();
    let channels = usize::from(config.channels);
    // Nearest-neighbour against the device clock, as interview-sim does: speech
    // into a transcriber does not need better.
    let step = f64::from(SAMPLE_RATE) / f64::from(config.sample_rate);
    let mut phase = 0.0f64;

    let stream = device
        .build_output_stream(
            config,
            move |out: &mut [f32], _info: &cpal::OutputCallbackInfo| {
                let mut queue = queue.lock().unwrap_or_else(PoisonError::into_inner);
                for frame in out.chunks_mut(channels) {
                    let value = queue.front().copied().unwrap_or(0.0);
                    phase += step;
                    while phase >= 1.0 {
                        queue.pop_front();
                        phase -= 1.0;
                    }
                    for slot in frame.iter_mut() {
                        *slot = value;
                    }
                }
            },
            |error| tracing::warn!(target: "live", %error, "playback stream error"),
            None,
        )
        .map_err(|error| AppError::internal(format!("could not open the output: {error}")))?;
    stream
        .play()
        .map_err(|error| AppError::internal(format!("could not start the output: {error}")))?;
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm16_is_scaled_to_unit_range() {
        let samples: Vec<f32> = pcm16_to_f32(&[0x00, 0x80, 0x00, 0x00, 0xFF, 0x7F]).collect();
        assert_eq!(samples.len(), 3);
        assert!((samples[0] + 1.0).abs() < 1e-6);
        assert!(samples[1].abs() < 1e-6);
        assert!((samples[2] - 0.99997).abs() < 1e-4);
    }

    #[test]
    fn a_trailing_odd_byte_is_ignored() {
        assert_eq!(pcm16_to_f32(&[0, 0, 7]).count(), 1);
    }
}
