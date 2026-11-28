//! The stages worth timing.
//!
//! Each one is a gap somebody actually feels. Not "how long did the request
//! take" — that is a provider's number — but how long the person reading the
//! overlay waited between doing something and seeing the first useful thing.
//!
//! Time to *first* token rather than total, everywhere it applies. Someone
//! reading an answer aloud can start on the first clause; waiting for the last
//! one would put them a sentence behind the conversation.

use crate::macros::string_enum;

string_enum! {
    /// A measured gap in the interview loop.
    Stage {
        /// Audio leaving the capture pipeline until the first partial appears.
        AudioToPartial => "audio_to_partial",
        /// A committed transcript line until the conversation model has read it.
        TranscriptToQuestion => "transcript_to_question",
        /// A finished question until the first candidate comes back from the vault.
        QuestionToRetrieval => "question_to_retrieval",
        /// Candidates in until the judge has decided what counts as evidence.
        RetrievalToEvidence => "retrieval_to_evidence",
        /// A finished question until the first token of its answer.
        QuestionToAnswerToken => "question_to_answer_token",
        /// The hotkey until the screenshot is in memory.
        HotkeyToScreenshot => "hotkey_to_screenshot",
        /// A screenshot until the first token of the vision model's reading.
        ScreenshotToVisionToken => "screenshot_to_vision_token",
        /// A coding question until the first token of code.
        QuestionToCodeToken => "question_to_code_token",
        /// A finished question until its screen reading is in hand.
        ///
        /// Local because the reading was already prepared while the question
        /// was still being asked. If this stage is slow, the preparation did
        /// not overlap and the capture is back on the critical path.
        QuestionToCachedScreen => "question_to_cached_screen",
        /// A finished question until the orchestrator has chosen its
        /// specialists.
        QuestionToOrchestrationDecision => "question_to_orchestration_decision",
        /// The specialist decision until every report that will be used is in.
        DecisionToSpecialistReports => "decision_to_specialist_reports",
        /// A newer question until the run it superseded stops emitting.
        ///
        /// The one stage where a miss is visible as *wrong* text rather than
        /// late text: an answer to the previous question still arriving.
        CancellationToSilence => "cancellation_to_silence",
        /// A finished question until the first token of an orchestrated answer.
        ///
        /// Separate from the direct target: a run that consulted specialists is
        /// allowed to be slower, and averaging the two hides both.
        QuestionToOrchestratedToken => "question_to_orchestrated_token",
        /// A finished question until text is actually on the reader's screen.
        ///
        /// The only stage measured from the overlay. Every other answer timing
        /// is when *we* produced something; this is when someone could read it.
        QuestionToVisibleAnswer => "question_to_visible_answer",

        // The training loop. Nobody is waiting on an answer here, but somebody
        // is waiting on a panel: the four gaps below are what specification §18
        // asks for under system metrics, and they are recorded through this
        // recorder rather than through a second one so that the sample count
        // travels with them and a stage nothing exercised stays absent.
        /// A closed exchange until it is a reviewable pair in the panel.
        ///
        /// The whole of it, including the reading below — that is what somebody
        /// waits through after they stop talking. [`Self::TrainingPairAnalysis`]
        /// is the model call inside it, broken out because a slow provider and
        /// slow bookkeeping are not the same defect.
        TrainingPairing => "training_pairing",
        /// A finished transcript until every exchange in it has been read out.
        TrainingHarvest => "training_harvest",
        /// A captured pair until a model has finished reading it.
        TrainingPairAnalysis => "training_pair_analysis",
        /// The candidate voice profile being derived from its samples again.
        VoiceProfileRebuild => "voice_profile_rebuild",
    }
}

impl Stage {
    /// What this measures, in words, for the report.
    pub const fn describe(self) -> &'static str {
        match self {
            Self::AudioToPartial => "audio → partial transcript",
            Self::TranscriptToQuestion => "transcript → question detection",
            Self::QuestionToRetrieval => "question → first retrieval result",
            Self::RetrievalToEvidence => "retrieval → evidence decision",
            Self::QuestionToAnswerToken => "question → answer first token",
            Self::HotkeyToScreenshot => "hotkey → screenshot",
            Self::ScreenshotToVisionToken => "screenshot → vision first token",
            Self::QuestionToCodeToken => "question → first code token",
            Self::QuestionToCachedScreen => "question → cached screen reading",
            Self::QuestionToOrchestrationDecision => "question → specialist decision",
            Self::DecisionToSpecialistReports => "specialist decision → reports in",
            Self::CancellationToSilence => "newer question → old run silent",
            Self::QuestionToOrchestratedToken => "question → orchestrated first token",
            Self::QuestionToVisibleAnswer => "question → text on screen",
            Self::TrainingPairing => "closed exchange → reviewable pair",
            Self::TrainingHarvest => "finished transcript → exchanges read out",
            Self::TrainingPairAnalysis => "captured pair → model has read it",
            Self::VoiceProfileRebuild => "voice samples → profile derived",
        }
    }

    /// The p95 this stage is aiming at, in milliseconds.
    ///
    /// These are targets, not thresholds that fail a build. A number that is
    /// missed is information about the model and the network on this machine;
    /// turning it into a red test would mean the suite fails when somebody's
    /// wifi is slow, which teaches nobody anything.
    pub const fn target_p95_ms(self) -> u64 {
        match self {
            // Local work: capture, framing, a screen grab, a lookup in a cache
            // that was filled while the question was still being asked. These
            // are the ones where a miss really is a defect in our code.
            Self::QuestionToCachedScreen => 50,
            // A cancellation is a flag being read; a rebuild is arithmetic over
            // a capped example list written to one small file. Both are ours to
            // fix if they are slow.
            Self::CancellationToSilence | Self::VoiceProfileRebuild => 250,
            Self::HotkeyToScreenshot => 400,
            Self::AudioToPartial => 1_200,
            // A model call each, on the fast roles.
            Self::TranscriptToQuestion => 2_000,
            Self::QuestionToRetrieval | Self::QuestionToOrchestrationDecision => 2_500,
            Self::RetrievalToEvidence => 3_000,
            // The ones a person is waiting through.
            Self::QuestionToAnswerToken | Self::QuestionToVisibleAnswer => 4_000,
            Self::ScreenshotToVisionToken => 5_000,
            // The last of these is off the answer path: one model call reading
            // a finished pair, where the target is what keeps a review panel
            // feeling live rather than what keeps somebody in a conversation.
            Self::QuestionToCodeToken
            | Self::QuestionToOrchestratedToken
            | Self::DecisionToSpecialistReports
            | Self::TrainingPairAnalysis => 6_000,
            Self::TrainingPairing => 8_000,
            // A whole interview, read in one pass. Measured because it is the
            // one training gap somebody genuinely sits and waits through.
            Self::TrainingHarvest => 60_000,
        }
    }

    /// Whether this stage is local work rather than a round trip to a provider.
    ///
    /// Worth separating in a report: a slow local stage is ours to fix, and a
    /// slow remote one usually is not.
    pub const fn is_local(self) -> bool {
        matches!(
            self,
            Self::HotkeyToScreenshot
                | Self::AudioToPartial
                | Self::QuestionToCachedScreen
                | Self::CancellationToSilence
                | Self::VoiceProfileRebuild
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_stage_the_specification_names_is_here() {
        // Adding a stage here without adding it to `BenchmarkStage` and
        // `STAGE_LABELS` in `src/lib/types.ts` leaves the diagnostics table
        // rendering `undefined` for the new row. TypeScript cannot see this
        // enum, so this count is the only thing that will remind you.
        assert_eq!(
            Stage::ALL.len(),
            18,
            "also update BenchmarkStage and STAGE_LABELS in src/lib/types.ts"
        );
    }

    #[test]
    fn direct_and_orchestrated_first_tokens_are_measured_separately() {
        // A run that consulted specialists is allowed to be slower. Averaging
        // the two hides a direct regression behind an orchestrated budget and
        // makes an orchestrated miss look like a direct one.
        assert!(
            Stage::QuestionToOrchestratedToken.target_p95_ms()
                > Stage::QuestionToAnswerToken.target_p95_ms()
        );
    }

    #[test]
    fn a_prepared_screen_reading_is_held_to_a_lookup_rather_than_a_capture() {
        // The capture happened while the question was still being asked. If
        // this stage drifts towards the capture target, preparation stopped
        // overlapping and is back on the critical path.
        assert!(Stage::QuestionToCachedScreen.is_local());
        assert!(
            Stage::QuestionToCachedScreen.target_p95_ms()
                < Stage::HotkeyToScreenshot.target_p95_ms()
        );
    }

    #[test]
    fn every_stage_describes_itself_and_has_a_target() {
        for stage in Stage::ALL {
            assert!(stage.describe().contains('→'), "{stage} has no description");
            assert!(stage.target_p95_ms() > 0, "{stage} has no target");
        }
    }

    #[test]
    fn a_local_stage_is_held_to_a_tighter_target_than_a_round_trip() {
        // A slow local stage is ours to fix; a slow remote one usually is not.
        assert!(Stage::HotkeyToScreenshot.is_local());
        assert!(!Stage::QuestionToAnswerToken.is_local());
        assert!(
            Stage::HotkeyToScreenshot.target_p95_ms()
                < Stage::QuestionToAnswerToken.target_p95_ms()
        );
    }

    #[test]
    fn stage_names_round_trip_through_their_text_form() {
        for stage in Stage::ALL {
            assert_eq!(stage.as_str().parse::<Stage>(), Ok(*stage));
        }
    }
}
