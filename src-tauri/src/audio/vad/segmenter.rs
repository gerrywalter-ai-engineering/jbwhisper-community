use std::collections::VecDeque;
use std::sync::Arc;

use serde::Serialize;

use crate::audio::AudioSource;
use crate::config::VadConfig;

use super::VadDecision;

#[derive(Debug, Clone, PartialEq)]
pub struct SpeechSpan {
    pub id: u64,
    pub source: AudioSource,
    pub started_at_ns: u64,
    pub ended_at_ns: Option<u64>,
    pub samples: Arc<[f32]>,
    pub sample_rate: u32,
    pub onset_confidence: f32,
    pub end_confidence: f32,
    pub truncated: bool,
    pub logical_turn_id: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeechSpanSummary {
    pub id: u64,
    pub source: AudioSource,
    pub started_at_ns: u64,
    pub ended_at_ns: Option<u64>,
    pub duration_ms: u64,
    pub sample_rate: u32,
    pub onset_confidence: f32,
    pub end_confidence: f32,
    pub truncated: bool,
    pub logical_turn_id: u64,
}

impl SpeechSpan {
    pub fn summary(&self) -> SpeechSpanSummary {
        let ended_at_ns = self.ended_at_ns.unwrap_or_else(|| {
            self.started_at_ns + samples_to_ns(self.samples.len(), self.sample_rate)
        });
        SpeechSpanSummary {
            id: self.id,
            source: self.source,
            started_at_ns: self.started_at_ns,
            ended_at_ns: self.ended_at_ns,
            duration_ms: ended_at_ns.saturating_sub(self.started_at_ns) / 1_000_000,
            sample_rate: self.sample_rate,
            onset_confidence: self.onset_confidence,
            end_confidence: self.end_confidence,
            truncated: self.truncated,
            logical_turn_id: self.logical_turn_id,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SpeechSpanEvent {
    Started(SpeechSpan),
    Updated(SpeechSpan),
    Stopped(SpeechSpan),
}

#[derive(Debug, Clone)]
struct PrerollFrame {
    timestamp_ns: u64,
    samples: Arc<[f32]>,
}

#[derive(Debug)]
pub struct SpeechSegmenter {
    source: AudioSource,
    sample_rate: u32,
    frame_ms: u32,
    pre_roll_frames: usize,
    max_span_frames: usize,
    next_span_id: u64,
    next_turn_id: u64,
    preroll: VecDeque<PrerollFrame>,
    active: Option<ActiveSpan>,
}

#[derive(Debug)]
struct ActiveSpan {
    id: u64,
    logical_turn_id: u64,
    started_at_ns: u64,
    frames: u32,
    samples: Vec<f32>,
    onset_confidence: f32,
}

impl SpeechSegmenter {
    pub fn new(source: AudioSource, sample_rate: u32, frame_ms: u32, config: &VadConfig) -> Self {
        Self {
            source,
            sample_rate,
            frame_ms,
            pre_roll_frames: frames_for_ms(config.pre_roll_ms, frame_ms),
            max_span_frames: frames_for_ms(config.max_span_ms, frame_ms).max(1),
            next_span_id: 1,
            next_turn_id: 1,
            preroll: VecDeque::new(),
            active: None,
        }
    }

    pub fn process_frame(
        &mut self,
        timestamp_ns: u64,
        samples: Arc<[f32]>,
        decision: VadDecision,
    ) -> Vec<SpeechSpanEvent> {
        self.push_preroll(timestamp_ns, Arc::clone(&samples));

        if !decision.is_speech() {
            return if self.active.is_some() && decision.changed {
                vec![SpeechSpanEvent::Stopped(self.finish_span(
                    Some(timestamp_ns + frame_ns(self.frame_ms)),
                    decision,
                    false,
                ))]
            } else {
                Vec::new()
            };
        }

        let started = self.active.is_none();
        if started {
            self.start_span(decision);
        } else if let Some(active) = &mut self.active {
            active.samples.extend_from_slice(&samples);
            active.frames = active.frames.saturating_add(1);
        }

        if self
            .active
            .as_ref()
            .is_some_and(|active| active.frames as usize >= self.max_span_frames)
        {
            let span =
                self.finish_span(Some(timestamp_ns + frame_ns(self.frame_ms)), decision, true);
            self.start_span(decision);
            return vec![SpeechSpanEvent::Stopped(span)];
        }

        self.active
            .as_ref()
            .map(|active| {
                let span = self.span_from_active(active, None, decision, false);
                if started {
                    SpeechSpanEvent::Started(span)
                } else {
                    SpeechSpanEvent::Updated(span)
                }
            })
            .into_iter()
            .collect()
    }

    pub fn close_truncated(&mut self, ended_at_ns: u64) -> Option<SpeechSpanEvent> {
        self.active.take().map(|active| {
            SpeechSpanEvent::Stopped(self.span_from_parts(active, Some(ended_at_ns), 0.0, true))
        })
    }

    fn push_preroll(&mut self, timestamp_ns: u64, samples: Arc<[f32]>) {
        self.preroll.push_back(PrerollFrame {
            timestamp_ns,
            samples,
        });
        while self.preroll.len() > self.pre_roll_frames {
            self.preroll.pop_front();
        }
    }

    fn start_span(&mut self, decision: VadDecision) {
        let id = self.next_span_id;
        self.next_span_id = self.next_span_id.saturating_add(1);
        let logical_turn_id = self.next_turn_id;
        let started_at_ns = self.preroll.front().map_or(0, |frame| frame.timestamp_ns);
        let mut collected = Vec::new();
        for frame in &self.preroll {
            collected.extend_from_slice(&frame.samples);
        }
        self.active = Some(ActiveSpan {
            id,
            logical_turn_id,
            started_at_ns,
            frames: self.preroll.len() as u32,
            samples: collected,
            onset_confidence: confidence(decision),
        });
    }

    fn finish_span(
        &mut self,
        ended_at_ns: Option<u64>,
        decision: VadDecision,
        truncated: bool,
    ) -> SpeechSpan {
        let active = self.active.take().expect("active span exists");
        if !truncated {
            self.next_turn_id = self.next_turn_id.saturating_add(1);
        }
        self.span_from_parts(active, ended_at_ns, confidence(decision), truncated)
    }

    fn span_from_active(
        &self,
        active: &ActiveSpan,
        ended_at_ns: Option<u64>,
        decision: VadDecision,
        truncated: bool,
    ) -> SpeechSpan {
        SpeechSpan {
            id: active.id,
            source: self.source,
            started_at_ns: active.started_at_ns,
            ended_at_ns,
            samples: Arc::from(active.samples.clone()),
            sample_rate: self.sample_rate,
            onset_confidence: active.onset_confidence,
            end_confidence: confidence(decision),
            truncated,
            logical_turn_id: active.logical_turn_id,
        }
    }

    fn span_from_parts(
        &self,
        active: ActiveSpan,
        ended_at_ns: Option<u64>,
        end_confidence: f32,
        truncated: bool,
    ) -> SpeechSpan {
        SpeechSpan {
            id: active.id,
            source: self.source,
            started_at_ns: active.started_at_ns,
            ended_at_ns,
            samples: Arc::from(active.samples),
            sample_rate: self.sample_rate,
            onset_confidence: active.onset_confidence,
            end_confidence,
            truncated,
            logical_turn_id: active.logical_turn_id,
        }
    }
}

const fn frames_for_ms(duration_ms: u32, frame_ms: u32) -> usize {
    let frame_ms = if frame_ms == 0 { 1 } else { frame_ms };
    duration_ms.div_ceil(frame_ms) as usize
}

fn frame_ns(frame_ms: u32) -> u64 {
    u64::from(frame_ms) * 1_000_000
}

fn samples_to_ns(samples: usize, sample_rate: u32) -> u64 {
    if sample_rate == 0 {
        return 0;
    }
    samples as u64 * 1_000_000_000 / u64::from(sample_rate)
}

fn confidence(decision: VadDecision) -> f32 {
    if decision.is_speech() {
        1.0
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::vad::SpeechState;
    use crate::config::{VadBackendKind, VadConfig};

    const FRAME_MS: u32 = 20;
    const SAMPLE_RATE: u32 = 16_000;

    fn config() -> VadConfig {
        VadConfig {
            enabled: true,
            backend: VadBackendKind::Energy,
            speech_threshold_dbfs: -38.0,
            silence_threshold_dbfs: -45.0,
            min_speech_ms: 120,
            hangover_ms: 420,
            pre_roll_ms: 40,
            max_span_ms: 80,
        }
    }

    fn frame(value: f32) -> Arc<[f32]> {
        Arc::from(vec![value; 320])
    }

    fn decision(state: SpeechState, changed: bool) -> VadDecision {
        VadDecision {
            state,
            level_dbfs: if matches!(state, SpeechState::Speaking) {
                -20.0
            } else {
                f32::NEG_INFINITY
            },
            changed,
        }
    }

    #[test]
    fn speech_start_includes_preroll() {
        let mut segmenter =
            SpeechSegmenter::new(AudioSource::Microphone, SAMPLE_RATE, FRAME_MS, &config());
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
        assert_eq!(span.started_at_ns, 20_000_000);
        assert_eq!(span.samples.len(), 640);
    }

    #[test]
    fn source_shutdown_closes_active_span_as_truncated() {
        let mut segmenter =
            SpeechSegmenter::new(AudioSource::System, SAMPLE_RATE, FRAME_MS, &config());
        let _ = segmenter.process_frame(0, frame(0.2), decision(SpeechState::Speaking, true));

        let Some(SpeechSpanEvent::Stopped(span)) = segmenter.close_truncated(20_000_000) else {
            panic!("expected truncated stop");
        };
        assert!(span.truncated);
        assert_eq!(span.ended_at_ns, Some(20_000_000));
    }

    #[test]
    fn long_speech_is_split_into_bounded_chunks_in_one_logical_turn() {
        let mut segmenter =
            SpeechSegmenter::new(AudioSource::System, SAMPLE_RATE, FRAME_MS, &config());
        let mut stopped = None;
        for frame_index in 0..4 {
            for event in segmenter.process_frame(
                frame_index * 20_000_000,
                frame(0.2),
                decision(SpeechState::Speaking, frame_index == 0),
            ) {
                if let SpeechSpanEvent::Stopped(span) = event {
                    stopped = Some(span);
                }
            }
        }

        let span = stopped.expect("bounded chunk stopped");
        assert!(span.truncated);
        assert_eq!(span.logical_turn_id, 1);
    }

    #[test]
    fn independent_segmenters_keep_independent_source_state() {
        let mut system =
            SpeechSegmenter::new(AudioSource::System, SAMPLE_RATE, FRAME_MS, &config());
        let mut mic =
            SpeechSegmenter::new(AudioSource::Microphone, SAMPLE_RATE, FRAME_MS, &config());

        assert!(!system
            .process_frame(0, frame(0.2), decision(SpeechState::Speaking, true))
            .is_empty());
        assert!(mic
            .process_frame(0, frame(0.0), decision(SpeechState::Silent, false))
            .is_empty());
    }
}
