use std::sync::Arc;

use sb_interviewer_lib::audio::vad::segmenter::{SpeechSegmenter, SpeechSpanEvent};
use sb_interviewer_lib::audio::vad::{SpeechState, Vad, VadDecision};
use sb_interviewer_lib::audio::AudioSource;
use sb_interviewer_lib::config::{VadBackendKind, VadConfig};

const FRAME_MS: u32 = 20;
const SAMPLE_RATE: u32 = 16_000;
const FRAME_SAMPLES: usize = 320;

fn config() -> VadConfig {
    VadConfig {
        enabled: true,
        backend: VadBackendKind::Energy,
        speech_threshold_dbfs: -38.0,
        silence_threshold_dbfs: -45.0,
        min_speech_ms: 120,
        hangover_ms: 420,
        pre_roll_ms: 240,
        max_span_ms: 8_000,
    }
}

fn fast_config() -> VadConfig {
    VadConfig {
        min_speech_ms: 20,
        hangover_ms: 40,
        pre_roll_ms: 40,
        max_span_ms: 80,
        ..config()
    }
}

fn tone(dbfs: f32) -> Vec<f32> {
    let amplitude = 10f32.powf(dbfs / 20.0);
    (0..FRAME_SAMPLES)
        .map(|i| if i % 2 == 0 { amplitude } else { -amplitude })
        .collect()
}

fn frame(value: f32) -> Arc<[f32]> {
    Arc::from(vec![value; FRAME_SAMPLES])
}

fn decision(state: SpeechState, changed: bool) -> VadDecision {
    VadDecision {
        state,
        level_dbfs: if state == SpeechState::Speaking {
            -20.0
        } else {
            -100.0
        },
        changed,
    }
}

#[test]
fn quiet_room_low_speech_and_transients_do_not_open_spans() {
    let mut vad = Vad::new(config());
    for _ in 0..50 {
        assert!(!vad.process(&tone(-80.0), FRAME_MS).is_speech());
    }

    for _ in 0..20 {
        assert!(
            !vad.process(&tone(-42.0), FRAME_MS).is_speech(),
            "speech below the configured onset threshold must stay silent"
        );
    }

    assert!(
        !vad.process(&tone(-6.0), FRAME_MS).is_speech(),
        "one loud transient is shorter than min_speech_ms"
    );
    for _ in 0..10 {
        assert!(!vad.process(&tone(-80.0), FRAME_MS).is_speech());
    }
}

#[test]
fn disabled_mode_treats_frames_as_speech_without_dropping_source() {
    let mut config = config();
    config.backend = VadBackendKind::Disabled;
    let mut vad = Vad::new(config);

    let decision = vad.process(&tone(-100.0), FRAME_MS);

    assert!(decision.is_speech());
    assert!(decision.changed);
}

#[test]
fn preroll_keeps_audio_before_the_confirmed_onset() {
    let config = fast_config();
    let mut segmenter =
        SpeechSegmenter::new(AudioSource::Microphone, SAMPLE_RATE, FRAME_MS, &config);

    assert!(segmenter
        .process_frame(0, frame(0.0), decision(SpeechState::Silent, false))
        .is_empty());
    assert!(segmenter
        .process_frame(20_000_000, frame(0.1), decision(SpeechState::Silent, false))
        .is_empty());

    let events = segmenter.process_frame(
        40_000_000,
        frame(0.2),
        decision(SpeechState::Speaking, true),
    );

    let SpeechSpanEvent::Started(span) = &events[0] else {
        panic!("expected started event");
    };
    assert_eq!(span.source, AudioSource::Microphone);
    assert_eq!(span.started_at_ns, 20_000_000);
    assert_eq!(span.samples.len(), FRAME_SAMPLES * 2);
}

#[test]
fn long_speech_chunks_stay_in_one_logical_turn_until_pause() {
    let config = fast_config();
    let mut segmenter = SpeechSegmenter::new(AudioSource::System, SAMPLE_RATE, FRAME_MS, &config);
    let mut stopped = Vec::new();

    for frame_index in 0..5 {
        for event in segmenter.process_frame(
            frame_index * 20_000_000,
            frame(0.2),
            decision(SpeechState::Speaking, frame_index == 0),
        ) {
            if let SpeechSpanEvent::Stopped(span) = event {
                stopped.push(span);
            }
        }
    }

    assert_eq!(stopped.len(), 1);
    assert!(stopped[0].truncated);
    assert_eq!(stopped[0].logical_turn_id, 1);

    let events =
        segmenter.process_frame(100_000_000, frame(0.0), decision(SpeechState::Silent, true));
    let SpeechSpanEvent::Stopped(paused) = &events[0] else {
        panic!("expected pause stop");
    };
    assert!(!paused.truncated);
    assert_eq!(paused.logical_turn_id, 1);
}

#[test]
fn each_source_keeps_independent_segmentation_state() {
    let config = fast_config();
    let mut system = SpeechSegmenter::new(AudioSource::System, SAMPLE_RATE, FRAME_MS, &config);
    let mut mic = SpeechSegmenter::new(AudioSource::Microphone, SAMPLE_RATE, FRAME_MS, &config);

    assert!(!system
        .process_frame(0, frame(0.2), decision(SpeechState::Speaking, true))
        .is_empty());
    assert!(mic
        .process_frame(0, frame(0.0), decision(SpeechState::Silent, false))
        .is_empty());
}

#[test]
fn source_shutdown_closes_open_span_as_truncated() {
    let config = fast_config();
    let mut segmenter = SpeechSegmenter::new(AudioSource::Aux, SAMPLE_RATE, FRAME_MS, &config);
    let _ = segmenter.process_frame(0, frame(0.2), decision(SpeechState::Speaking, true));

    let Some(SpeechSpanEvent::Stopped(span)) = segmenter.close_truncated(20_000_000) else {
        panic!("expected truncated stop");
    };

    assert_eq!(span.source, AudioSource::Aux);
    assert_eq!(span.ended_at_ns, Some(20_000_000));
    assert!(span.truncated);
}
