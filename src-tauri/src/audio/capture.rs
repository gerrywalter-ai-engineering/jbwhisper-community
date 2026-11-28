//! Device capture.
//!
//! Two constraints shape everything here.
//!
//! **The capture callback must never block.** It runs on a driver thread with a
//! hard deadline; if it waits on a lock, an allocation the allocator has to grow,
//! a disk write or a network socket, the driver drops audio and the transcript
//! develops holes. So the callback does exactly one thing: convert samples to
//! `f32` and push them into a lock-free single-producer ring buffer. When the
//! ring is full it drops the excess and counts it, which is visible in
//! diagnostics — a bounded, measurable failure rather than a stall.
//!
//! **A `cpal::Stream` is not `Send` on Windows.** WASAPI streams belong to the
//! thread that created them, so each source owns a dedicated thread that builds
//! the stream, starts it, and then parks until it is told to stop.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::Arc;

use cpal::traits::{DeviceTrait, StreamTrait};
use cpal::SampleFormat;

use crate::audio::devices::{self, DeviceDirection};
use crate::audio::frame::{AudioSource, StreamFormat};
use crate::error::{AppError, Result};

/// Ring capacity as a multiple of the configured buffer duration. Three gives
/// the consumer room to be late without the driver ever finding the ring full.
const RING_HEADROOM: usize = 3;

/// What the capture thread reports back once the device is open.
///
/// The ring is created on the capture thread, because its size depends on the
/// format the driver actually gave us. The producer half stays inside the
/// callback; the consumer half comes back here.
#[derive(Debug)]
struct Opened {
    format: StreamFormat,
    consumer: rtrb::Consumer<f32>,
}

/// A running capture, and the means to stop it.
pub struct Capture {
    pub source: AudioSource,
    pub format: StreamFormat,
    /// Samples the driver produced that did not fit in the ring.
    pub dropped_samples: Arc<AtomicU64>,
    /// Set when the device fails after it was opened, e.g. it was unplugged.
    pub failed: Arc<AtomicU64>,
    stop: Option<mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl std::fmt::Debug for Capture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Capture")
            .field("source", &self.source)
            .field("format", &self.format)
            .field(
                "dropped_samples",
                &self.dropped_samples.load(Ordering::Relaxed),
            )
            .finish_non_exhaustive()
    }
}

impl Capture {
    pub fn has_failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed) > 0
    }

    pub fn dropped(&self) -> u64 {
        self.dropped_samples.load(Ordering::Relaxed)
    }

    /// Stop the stream and wait for its thread to finish.
    pub fn stop(&mut self) {
        if let Some(stop) = self.stop.take() {
            // An error means the thread is already gone, which is fine.
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Open a device and start capturing.
///
/// Blocks until the stream is running, then returns it together with the
/// consumer end of its ring buffer. `buffer_ms` sizes the ring.
pub fn start(
    source: AudioSource,
    device_name: Option<String>,
    buffer_ms: u32,
) -> Result<(Capture, rtrb::Consumer<f32>)> {
    let direction = devices::direction_for(source);
    let dropped_samples = Arc::new(AtomicU64::new(0));
    let failed = Arc::new(AtomicU64::new(0));

    let (ready_tx, ready_rx) = mpsc::channel::<Result<Opened>>();
    let (stop_tx, stop_rx) = mpsc::channel::<()>();

    let thread_dropped = Arc::clone(&dropped_samples);
    let thread_failed = Arc::clone(&failed);

    // The device, the stream and everything they touch live on this thread.
    let thread = std::thread::Builder::new()
        .name(format!("audio-capture-{source}"))
        .spawn(move || {
            let outcome = open(
                source,
                direction,
                device_name.as_deref(),
                buffer_ms,
                &thread_dropped,
                &thread_failed,
            );

            match outcome {
                Ok((stream, format, consumer)) => {
                    if let Err(error) = stream.play() {
                        let _ = ready_tx.send(Err(AppError::internal(format!(
                            "could not start capture on {source}: {error}"
                        ))));
                        return;
                    }

                    let _ = ready_tx.send(Ok(Opened { format, consumer }));

                    // Park until asked to stop. Dropping the stream here, on the
                    // thread that made it, is what WASAPI requires.
                    let _ = stop_rx.recv();
                    drop(stream);
                    tracing::debug!(%source, "capture stopped");
                }
                Err(error) => {
                    let _ = ready_tx.send(Err(error));
                }
            }
        })
        .map_err(|error| AppError::internal(format!("could not spawn capture thread: {error}")))?;

    let opened = ready_rx
        .recv()
        .map_err(|_| AppError::internal(format!("capture thread for {source} exited early")))??;

    tracing::info!(
        %source,
        device = %opened.format.device,
        sample_rate = opened.format.sample_rate,
        channels = opened.format.channels,
        "capture started"
    );

    Ok((
        Capture {
            source,
            format: opened.format,
            dropped_samples,
            failed,
            stop: Some(stop_tx),
            thread: Some(thread),
        },
        opened.consumer,
    ))
}

fn open(
    source: AudioSource,
    direction: DeviceDirection,
    device_name: Option<&str>,
    buffer_ms: u32,
    dropped: &Arc<AtomicU64>,
    failed: &Arc<AtomicU64>,
) -> Result<(cpal::Stream, StreamFormat, rtrb::Consumer<f32>)> {
    let device = devices::resolve(direction, device_name)?;
    let supported = devices::default_config(&device, direction)?;

    let format = StreamFormat {
        device: devices::device_name(&device).unwrap_or_else(|| "unknown device".into()),
        sample_rate: supported.sample_rate(),
        channels: supported.channels(),
    };

    // Sized from the format the driver actually gave us.
    let capacity = ring_capacity(format.sample_rate, format.channels, buffer_ms);
    let (producer, consumer) = rtrb::RingBuffer::<f32>::new(capacity);
    let buffer_samples = capacity / RING_HEADROOM;

    let sample_format = supported.sample_format();
    let config = supported.config();

    let error_failed = Arc::clone(failed);
    let error_source = source;
    let on_error = move |error: cpal::Error| {
        error_failed.fetch_add(1, Ordering::Relaxed);
        tracing::warn!(source = %error_source, %error, "audio device error");
    };

    // The driver may hand us any of these; convert on the spot rather than
    // carrying a format tag through the pipeline.
    let stream = match sample_format {
        SampleFormat::F32 => build(
            &device,
            config,
            buffer_samples,
            producer,
            dropped,
            on_error,
            |sample: f32| sample,
        ),
        SampleFormat::I16 => build(
            &device,
            config,
            buffer_samples,
            producer,
            dropped,
            on_error,
            |sample: i16| f32::from(sample) / 32_768.0,
        ),
        SampleFormat::I32 => build(
            &device,
            config,
            buffer_samples,
            producer,
            dropped,
            on_error,
            |sample: i32| sample as f32 / 2_147_483_648.0,
        ),
        SampleFormat::U16 => build(
            &device,
            config,
            buffer_samples,
            producer,
            dropped,
            on_error,
            |sample: u16| (f32::from(sample) - 32_768.0) / 32_768.0,
        ),
        SampleFormat::I8 => build(
            &device,
            config,
            buffer_samples,
            producer,
            dropped,
            on_error,
            |sample: i8| f32::from(sample) / 128.0,
        ),
        SampleFormat::U8 => build(
            &device,
            config,
            buffer_samples,
            producer,
            dropped,
            on_error,
            |sample: u8| (f32::from(sample) - 128.0) / 128.0,
        ),
        SampleFormat::F64 => build(
            &device,
            config,
            buffer_samples,
            producer,
            dropped,
            on_error,
            |sample: f64| sample as f32,
        ),
        other => {
            return Err(AppError::internal(format!(
                "`{}` uses the unsupported sample format {other:?}",
                format.device
            )))
        }
    }?;

    Ok((stream, format, consumer))
}

/// Build the stream for one concrete sample type.
#[allow(clippy::too_many_arguments)]
fn build<T, C, E>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    buffer_samples: usize,
    mut producer: rtrb::Producer<f32>,
    dropped: &Arc<AtomicU64>,
    on_error: E,
    convert: C,
) -> Result<cpal::Stream>
where
    T: cpal::SizedSample + Send + 'static,
    C: Fn(T) -> f32 + Send + 'static,
    E: FnMut(cpal::Error) + Send + 'static,
{
    let dropped = Arc::clone(dropped);
    // Reused across callbacks so the steady state does not allocate.
    let mut scratch: Vec<f32> = Vec::with_capacity(buffer_samples);

    device
        .build_input_stream::<T, _, _>(
            config,
            move |data: &[T], _info| {
                scratch.clear();
                if data.len() > scratch.capacity() {
                    // A driver handing us an unusually large burst. Growing here
                    // is a one-off; the alternative is dropping real audio.
                    scratch.reserve(data.len() - scratch.capacity());
                }
                scratch.extend(data.iter().map(|&sample| convert(sample)));

                // Never blocks: whatever does not fit is counted and discarded.
                let (_written, unwritten) = producer.push_partial_slice(&scratch);
                if !unwritten.is_empty() {
                    dropped.fetch_add(unwritten.len() as u64, Ordering::Relaxed);
                }
            },
            on_error,
            None,
        )
        .map_err(|error| AppError::internal(format!("could not open the audio stream: {error}")))
}

/// Ring capacity for a source, in samples.
pub const fn ring_capacity(sample_rate: u32, channels: u16, buffer_ms: u32) -> usize {
    let per_ms = sample_rate as usize * channels as usize / 1000;
    let capacity = per_ms * buffer_ms as usize * RING_HEADROOM;
    // Never zero, even for an absurd configuration.
    if capacity == 0 {
        1024
    } else {
        capacity
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_capacity_holds_the_configured_duration_with_headroom() {
        // 4 seconds of 48 kHz stereo, times the headroom factor.
        let capacity = ring_capacity(48_000, 2, 4_000);
        assert_eq!(capacity, 48 * 2 * 4_000 * RING_HEADROOM);
    }

    #[test]
    fn ring_capacity_is_never_zero() {
        assert!(ring_capacity(0, 0, 0) > 0);
        assert!(ring_capacity(8_000, 1, 1) > 0);
    }

    #[test]
    fn a_full_ring_drops_rather_than_blocks() {
        let (mut producer, consumer) = rtrb::RingBuffer::<f32>::new(4);
        let samples = [0.1, 0.2, 0.3, 0.4, 0.5, 0.6];

        let (written, unwritten) = producer.push_partial_slice(&samples);

        assert_eq!(written.len(), 4);
        assert_eq!(unwritten.len(), 2, "the excess is reported, not queued");
        drop(consumer);
    }
}
