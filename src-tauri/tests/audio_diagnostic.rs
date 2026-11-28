//! A diagnostic for "capture starts but nothing is transcribed".
//!
//! ```text
//! cargo test --test audio_diagnostic -- --ignored --nocapture --test-threads 1
//! ```
//!
//! Runs the real capture path for a few seconds per source and reports what
//! actually arrived: frames, level, and — the one that matters — whether local
//! VAD ever decided somebody was speaking.
//!
//! That last figure is the whole point. The transcription provider used here
//! has its own turn detection switched off, so it only transcribes when the
//! session is *committed*, and a commit happens on the falling edge of local
//! VAD. If VAD never fires, the socket sits happily connected, audio uploads
//! fine, and no transcript is ever produced. From the outside that looks
//! identical to a broken connection.
//!
//! Talk (or play something) while this runs.

use std::sync::Arc;
use std::time::{Duration, Instant};

use sb_interviewer_lib::audio::frame::SILENCE_DBFS;
use sb_interviewer_lib::audio::vad::segmenter::{SpeechSegmenter, SpeechSpanEvent};
use sb_interviewer_lib::audio::vad::Vad;
use sb_interviewer_lib::audio::{capture, AudioSource};
use sb_interviewer_lib::config::AudioConfig;

/// How long to listen on each source.
const LISTEN: Duration = Duration::from_secs(6);

#[test]
#[ignore = "needs real audio hardware, and someone to make a noise"]
fn what_the_capture_pipeline_actually_hears() {
    let catalogue = sb_interviewer_lib::audio::devices::catalogue().expect("devices enumerated");

    println!("\n=== OUTPUT DEVICES (system audio is captured from these) ===");
    for device in &catalogue.outputs {
        println!(
            "  {}{}  {} Hz, {} ch",
            device.name,
            if device.is_default { "  [default]" } else { "" },
            device.sample_rate,
            device.channels
        );
    }

    println!("\n=== INPUT DEVICES (the microphone comes from these) ===");
    for device in &catalogue.inputs {
        println!(
            "  {}{}  {} Hz, {} ch",
            device.name,
            if device.is_default { "  [default]" } else { "" },
            device.sample_rate,
            device.channels
        );
    }

    let config = AudioConfig::default();
    println!(
        "\nVAD: speech above {} dBFS, silence below {} dBFS\n",
        config.vad.speech_threshold_dbfs, config.vad.silence_threshold_dbfs
    );
    println!(
        "speaker diagnostics: identification is off by default; clustering/enrollment need packaged local embeddings"
    );
    println!(
        "interruption diagnostics: this hardware check reports VAD spans; semantic backchannel/barge-in classification is not wired here\n"
    );

    let mut verdicts = Vec::new();
    for source in [AudioSource::System, AudioSource::Microphone] {
        verdicts.push(listen(source, &config));
    }

    println!("\n=== WHAT THIS MEANS ===");
    for verdict in &verdicts {
        println!("  {verdict}");
    }
}

/// Check one named device, so "the default is silent" can be told apart from
/// "capture is broken".
///
/// Set `SB_DIAGNOSTIC_MIC` to a device name to point this at a specific one.
#[test]
#[ignore = "needs real audio hardware, and someone to make a noise"]
fn what_a_named_microphone_hears() {
    let Ok(wanted) = std::env::var("SB_DIAGNOSTIC_MIC") else {
        println!("set SB_DIAGNOSTIC_MIC to a device name to check a specific microphone");
        return;
    };

    let config = AudioConfig::default();
    println!(
        "
--- microphone: {wanted} ---"
    );
    println!(
        "{}",
        listen_on(AudioSource::Microphone, Some(wanted), &config)
    );
}

/// Capture one source and describe what came out of it.
fn listen(source: AudioSource, config: &AudioConfig) -> String {
    listen_on(source, None, config)
}

fn listen_on(source: AudioSource, device: Option<String>, config: &AudioConfig) -> String {
    println!("--- {source} ---");

    let (mut capture, mut consumer) = match capture::start(source, device, config.ring_buffer_ms) {
        Ok(started) => started,
        Err(error) => {
            println!("  could not start: {error}\n");
            return format!("{source}: WILL NEVER WORK — capture failed to start ({error})");
        }
    };

    println!(
        "  device {} at {} Hz, {} ch",
        capture.format.device, capture.format.sample_rate, capture.format.channels
    );
    println!("  listening for {}s — make some noise…", LISTEN.as_secs());

    let mut vad = Vad::new(config.vad.clone());
    let mut segmenter = SpeechSegmenter::new(
        source,
        capture.format.sample_rate,
        config.frame_ms,
        &config.vad,
    );
    let frame_samples = (capture.format.sample_rate as usize / 1_000) * config.frame_ms as usize;

    let mut buffer: Vec<f32> = Vec::with_capacity(frame_samples);
    let mut frames = 0u64;
    let mut speech_frames = 0u64;
    let mut rising_edges = 0u64;
    let mut stopped_spans = 0u64;
    let mut truncated_spans = 0u64;
    let mut longest_span_ms = 0u64;
    let mut peak = SILENCE_DBFS;
    let mut was_speaking = false;

    let deadline = Instant::now() + LISTEN;
    while Instant::now() < deadline {
        while let Ok(sample) = consumer.pop() {
            buffer.push(sample);

            if buffer.len() >= frame_samples {
                let timestamp_ns = frames * u64::from(config.frame_ms).saturating_mul(1_000_000);
                let samples: Arc<[f32]> = Arc::from(buffer.clone());
                let decision = vad.process(&samples, config.frame_ms);
                peak = peak.max(decision.level_dbfs);

                let speaking = decision.is_speech();
                if speaking && !was_speaking {
                    rising_edges += 1;
                }
                was_speaking = speaking;

                frames += 1;
                if speaking {
                    speech_frames += 1;
                }
                for event in segmenter.process_frame(timestamp_ns, samples, decision) {
                    if let SpeechSpanEvent::Stopped(span) = event {
                        let summary = span.summary();
                        stopped_spans += 1;
                        if summary.truncated {
                            truncated_spans += 1;
                        }
                        longest_span_ms = longest_span_ms.max(summary.duration_ms);
                    }
                }
                buffer.clear();
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    if let Some(SpeechSpanEvent::Stopped(span)) =
        segmenter.close_truncated(frames * u64::from(config.frame_ms).saturating_mul(1_000_000))
    {
        let summary = span.summary();
        stopped_spans += 1;
        if summary.truncated {
            truncated_spans += 1;
        }
        longest_span_ms = longest_span_ms.max(summary.duration_ms);
    }

    capture.stop();

    println!("  frames        {frames}");
    println!("  peak level    {peak:.1} dBFS");
    println!("  speech frames {speech_frames} ({rising_edges} turns detected)");
    println!("  speech spans  {stopped_spans} ({truncated_spans} truncated)");
    println!("  longest span  {longest_span_ms} ms");
    println!("  duplicates    not evaluated in single-source diagnostic mode");
    println!("  overlap       not evaluated in single-source diagnostic mode");

    let verdict = if frames == 0 {
        format!("{source}: NO AUDIO AT ALL — the device produced no frames")
    } else if peak <= SILENCE_DBFS + 1.0 {
        format!("{source}: DIGITAL SILENCE — frames arrive but every sample is zero")
    } else if rising_edges == 0 {
        format!(
            "{source}: TOO QUIET — peak {peak:.1} dBFS never crossed the {:.0} dBFS speech \
             threshold, so no turn is ever committed and nothing is transcribed",
            config.vad.speech_threshold_dbfs
        )
    } else {
        format!("{source}: OK — {rising_edges} turn(s) detected, peak {peak:.1} dBFS")
    };

    println!("  → {verdict}\n");
    verdict
}
