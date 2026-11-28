use crate::audio::AudioSource;
use crate::speaker::{SpeakerAttribution, SpeakerRole};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuestionRoutingDecision {
    pub should_evaluate: bool,
    pub source_only_fallback: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QuestionRoutingPolicy {
    degraded_questions_from: AudioSource,
    min_role_confidence: f32,
    practice_allows_candidate: bool,
}

impl QuestionRoutingPolicy {
    pub const fn new(degraded_questions_from: AudioSource, min_role_confidence: f32) -> Self {
        Self {
            degraded_questions_from,
            min_role_confidence,
            practice_allows_candidate: false,
        }
    }

    #[must_use]
    pub const fn for_practice(mut self) -> Self {
        self.practice_allows_candidate = true;
        self
    }

    pub fn decide(
        self,
        source: AudioSource,
        speaker: Option<&SpeakerAttribution>,
    ) -> QuestionRoutingDecision {
        let Some(speaker) = speaker else {
            return QuestionRoutingDecision {
                should_evaluate: source == self.degraded_questions_from,
                source_only_fallback: true,
            };
        };

        if speaker.role_confidence < self.min_role_confidence {
            return QuestionRoutingDecision {
                should_evaluate: false,
                source_only_fallback: false,
            };
        }

        QuestionRoutingDecision {
            should_evaluate: match speaker.role {
                SpeakerRole::Interviewer => true,
                SpeakerRole::Candidate => self.practice_allows_candidate,
                SpeakerRole::Host | SpeakerRole::Unknown => false,
            },
            source_only_fallback: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::speaker::{AttributionMethod, AttributionRevision, SpeakerId};

    fn speaker(role: SpeakerRole, source: AudioSource, confidence: f32) -> SpeakerAttribution {
        SpeakerAttribution {
            speaker_id: SpeakerId::new(format!("speaker_{role}")),
            display_name: None,
            role,
            source,
            acoustic_confidence: 0.9,
            role_confidence: confidence,
            method: AttributionMethod::SessionCluster,
            revision: AttributionRevision::new(1),
        }
    }

    #[test]
    fn source_only_fallback_uses_the_configured_question_source() {
        let policy = QuestionRoutingPolicy::new(AudioSource::System, 0.70);

        assert_eq!(
            policy.decide(AudioSource::System, None),
            QuestionRoutingDecision {
                should_evaluate: true,
                source_only_fallback: true,
            }
        );
        assert_eq!(
            policy.decide(AudioSource::Microphone, None),
            QuestionRoutingDecision {
                should_evaluate: false,
                source_only_fallback: true,
            }
        );
    }

    #[test]
    fn confident_interviewer_role_can_ask_from_any_source() {
        let policy = QuestionRoutingPolicy::new(AudioSource::System, 0.70);

        for source in AudioSource::ALL {
            assert!(
                policy
                    .decide(
                        *source,
                        Some(&speaker(SpeakerRole::Interviewer, *source, 0.91))
                    )
                    .should_evaluate,
                "interviewer role should route from {source}"
            );
        }
    }

    #[test]
    fn candidate_host_unknown_and_low_confidence_do_not_route_in_live_mode() {
        let policy = QuestionRoutingPolicy::new(AudioSource::System, 0.70);

        for role in [
            SpeakerRole::Candidate,
            SpeakerRole::Host,
            SpeakerRole::Unknown,
            SpeakerRole::Interviewer,
        ] {
            let confidence = if role == SpeakerRole::Interviewer {
                0.40
            } else {
                0.91
            };
            assert!(
                !policy
                    .decide(
                        AudioSource::System,
                        Some(&speaker(role, AudioSource::System, confidence))
                    )
                    .should_evaluate,
                "{role} should not route with confidence {confidence}"
            );
        }
    }

    #[test]
    fn practice_mode_is_the_only_candidate_routing_exception() {
        let policy = QuestionRoutingPolicy::new(AudioSource::Microphone, 0.70);
        let practice = policy.for_practice();
        let candidate = speaker(SpeakerRole::Candidate, AudioSource::Microphone, 0.90);

        assert!(
            !policy
                .decide(AudioSource::Microphone, Some(&candidate))
                .should_evaluate
        );
        assert!(
            practice
                .decide(AudioSource::Microphone, Some(&candidate))
                .should_evaluate
        );
    }
}
