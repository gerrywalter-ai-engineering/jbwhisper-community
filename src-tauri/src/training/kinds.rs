//! What a capture is, and what it is therefore allowed to become.
//!
//! A training session collects the same thing every time — a question, and the
//! words the candidate said after it — but the same recording means different
//! things depending on why it was made. An answer given in a mock interview is
//! the candidate's own history. A passage read aloud from a script is the
//! candidate's *delivery* of somebody else's sentences, and filing it as their
//! history would put words in their mouth that they never chose.
//!
//! ```text
//!                        evidence            voice
//!   interview            yes                 yes
//!   warm_up              only if configured  yes
//!   reading_calibration  never               yes, style only
//!   paraphrase_calibration never             yes
//!   drill                yes                 yes
//! ```
//!
//! The two rules live in one function each, and every caller asks them rather
//! than re-deriving the table. [`crate::voice::store::admit`] is the same idea
//! for voice samples, and the reason is the same: a sixth call site added later
//! must not be able to reach a different answer.
//!
//! **Reading and paraphrase calibration can never become candidate evidence.**
//! Not at any confidence, not under any configuration, and not by a reviewer
//! pressing Save — [`CaptureKind::never_evidence`] is the whole of that rule
//! and [`evidence_eligible`] cannot be configured past it. Specification §4.5
//! and acceptance criterion 3.

use crate::config::TrainingConfig;
use crate::macros::string_enum;

string_enum! {
    /// Why a pair was captured.
    ///
    /// Travels with the pair rather than being inferred from the session mode,
    /// because one session produces more than one kind: a guided session opens
    /// with a warm-up question and then trains categories, and a calibration
    /// session may end with a real answer somebody wanted to keep.
    CaptureKind {
        /// A question put to the candidate as an interview question, live or
        /// harvested from a recording. The ordinary case.
        Interview => "interview",
        /// A low-pressure opener, asked to settle the microphone and the
        /// speaker rather than to learn anything. Specification §7 step 2.
        WarmUp => "warm_up",
        /// The candidate reading a shipped passage aloud. The words are not
        /// theirs, so this measures pace and delivery and nothing else.
        ReadingCalibration => "reading_calibration",
        /// The candidate reading silently and then explaining the same idea in
        /// their own words. The wording is theirs; the subject is not.
        ParaphraseCalibration => "paraphrase_calibration",
        /// A concision, depth or challenge exercise on one question.
        Drill => "drill",
    }
}

// Written out rather than derived: `string_enum!` generates the enum, and
// `#[derive(Default)]` on an enum needs `#[default]` on a variant, which the
// macro has no way to place.
#[allow(clippy::derivable_impls)]
impl Default for CaptureKind {
    /// An ordinary interview answer, which is what every capture was before
    /// this type existed.
    fn default() -> Self {
        Self::Interview
    }
}

impl CaptureKind {
    /// How the panel names this kind of capture.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Interview => "Interview answer",
            Self::WarmUp => "Warm-up",
            Self::ReadingCalibration => "Reading calibration",
            Self::ParaphraseCalibration => "Paraphrase calibration",
            Self::Drill => "Drill",
        }
    }

    /// Why this capture may never be filed as the candidate's own knowledge.
    ///
    /// `None` for the kinds that may. `Some` is a sentence a candidate reads,
    /// because this refusal is one they will meet: the Save button is on the
    /// review panel for every pair, and being told "no" without being told why
    /// reads as a bug rather than as the safety property it is.
    pub const fn never_evidence(self) -> Option<&'static str> {
        match self {
            Self::Interview | Self::WarmUp | Self::Drill => None,
            Self::ReadingCalibration => Some(
                "A reading calibration is you speaking somebody else's sentences, so it teaches \
                 how you sound and never what you know. It cannot be saved as your own \
                 experience.",
            ),
            Self::ParaphraseCalibration => Some(
                "A paraphrase calibration is you explaining a passage we supplied, so the \
                 subject is not yours to claim. It teaches how you put things; it cannot be \
                 saved as your own experience.",
            ),
        }
    }
}

/// Whether a capture of this kind may be written to the vault as evidence.
///
/// The single authority. Two gates, in this order and never the other way
/// round:
///
/// 1. the kind itself, which no configuration can argue with, and
/// 2. what the trainer asked for this session.
///
/// `config` is the *effective* training configuration — the session's own
/// `capture_evidence` override already folded in by
/// [`crate::training::session::TrainingSession`] — so that a session started
/// with evidence capture switched off cannot file through a stale global.
pub fn evidence_eligible(kind: CaptureKind, config: &TrainingConfig) -> bool {
    if kind.never_evidence().is_some() {
        return false;
    }
    match kind {
        // Unreachable: both are refused above. Enumerated rather than folded
        // into a catch-all so that a kind added later has to state its answer
        // here instead of inheriting one.
        CaptureKind::ReadingCalibration | CaptureKind::ParaphraseCalibration => false,
        CaptureKind::Interview | CaptureKind::Drill => config.capture_evidence,
        // Specification §7 step 2: a warm-up exists to settle the microphone,
        // so its content is excluded from evidence by default — but somebody
        // whose warm-up produced a real answer can turn that round.
        CaptureKind::WarmUp => config.capture_evidence && config.warm_up_is_evidence,
    }
}

/// Whether a capture of this kind may teach the candidate's voice.
///
/// Every kind may, and that asymmetry with [`evidence_eligible`] is the point:
/// a passage read aloud says nothing about what somebody has done and a great
/// deal about how they say it. What is *not* decided here is whether a
/// particular sample is good enough — that is
/// [`crate::voice::store::admit`]'s job, and it applies afterwards, on the
/// sample rather than on the kind.
pub const fn voice_eligible(kind: CaptureKind) -> bool {
    match kind {
        CaptureKind::Interview
        | CaptureKind::WarmUp
        | CaptureKind::Drill
        | CaptureKind::ReadingCalibration
        | CaptureKind::ParaphraseCalibration => true,
    }
}

string_enum! {
    /// Who said the answer.
    ///
    /// Carried on every pair because it gates two different things — whether
    /// this becomes the candidate's knowledge, and whether it may teach their
    /// voice — and because a trainer correcting it later needs somewhere to
    /// put the correction.
    Speaker {
        /// The person being interviewed.
        Candidate => "candidate",
        /// Whoever is asking. An interviewer explaining their own question is
        /// neither evidence nor voice.
        Interviewer => "interviewer",
        /// Nobody could tell. A review decision, never a save.
        Unknown => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The configuration as it ships: evidence capture on, warm-ups excluded.
    fn config() -> TrainingConfig {
        TrainingConfig::default()
    }

    #[test]
    fn a_calibration_can_never_become_evidence_however_it_is_configured() {
        // Acceptance criterion 3, at the only place that decides it. The
        // permissive configuration is deliberately more permissive than any
        // real one: if a calibration could ever be evidence, it would be here.
        let permissive = TrainingConfig {
            capture_evidence: true,
            warm_up_is_evidence: true,
            auto_save_confidence: 0.0,
            ..config()
        };

        for kind in [
            CaptureKind::ReadingCalibration,
            CaptureKind::ParaphraseCalibration,
        ] {
            assert!(!evidence_eligible(kind, &permissive), "{kind}");
            assert!(!evidence_eligible(kind, &config()), "{kind}");
            assert!(
                kind.never_evidence().is_some(),
                "{kind} must be able to say why"
            );
        }
    }

    #[test]
    fn a_calibration_still_teaches_how_somebody_speaks() {
        // The other half of the rule, and the reason calibration exists at all.
        assert!(voice_eligible(CaptureKind::ReadingCalibration));
        assert!(voice_eligible(CaptureKind::ParaphraseCalibration));
    }

    #[test]
    fn a_warm_up_is_not_evidence_until_somebody_says_it_is() {
        // Specification §7 step 2. Off by default, and a single switch away.
        assert!(!evidence_eligible(CaptureKind::WarmUp, &config()));

        let counted = TrainingConfig {
            warm_up_is_evidence: true,
            ..config()
        };
        assert!(evidence_eligible(CaptureKind::WarmUp, &counted));
        assert!(
            voice_eligible(CaptureKind::WarmUp),
            "a warm-up always teaches style, whatever it is worth as knowledge"
        );
    }

    #[test]
    fn switching_evidence_capture_off_stops_every_kind_that_could_have_been_one() {
        let off = TrainingConfig {
            capture_evidence: false,
            warm_up_is_evidence: true,
            ..config()
        };
        for kind in CaptureKind::ALL {
            assert!(
                !evidence_eligible(*kind, &off),
                "{kind} must not be filed when the trainer turned evidence capture off"
            );
        }
    }

    #[test]
    fn an_ordinary_interview_answer_and_a_drill_are_both_evidence() {
        for kind in [CaptureKind::Interview, CaptureKind::Drill] {
            assert!(evidence_eligible(kind, &config()), "{kind}");
            assert!(kind.never_evidence().is_none(), "{kind}");
        }
    }

    #[test]
    fn every_kind_has_a_label_and_a_stable_wire_name() {
        for kind in CaptureKind::ALL {
            assert!(!kind.label().is_empty(), "{kind}");
            assert_eq!(
                kind.as_str().parse::<CaptureKind>().expect("round trips"),
                *kind
            );
        }
        assert_eq!(CaptureKind::default(), CaptureKind::Interview);
        assert_eq!(CaptureKind::WarmUp.as_str(), "warm_up");
    }

    #[test]
    fn a_speaker_round_trips_through_its_wire_name() {
        for speaker in Speaker::ALL {
            assert_eq!(
                speaker.as_str().parse::<Speaker>().expect("round trips"),
                *speaker
            );
        }
        assert_eq!(Speaker::Candidate.as_str(), "candidate");
    }
}
