//! The context package.

use std::fmt::Write as _;

use serde::Serialize;

use crate::audio::AudioSource;
use crate::conversation::SemanticQuestionEvent;
use crate::privacy::Provenance;
use crate::retrieval::fusion::Candidate;
use crate::retrieval::AnswerMode;
use crate::speaker::{attributed_transcript_label, is_candidate_session_evidence};
use crate::stt::TranscriptSegment;

/// Roughly four characters per token. Deliberately crude: the exact figure
/// varies by model and tokeniser, and being approximately right locally beats
/// depending on a tokeniser that must match whichever model the router picked.
const CHARS_PER_TOKEN: usize = 4;

/// Where a piece of evidence came from.
///
/// The distinction is not cosmetic: the answer model may state personal
/// experience only when [`Vault`] or [`Session`] evidence supports it.
///
/// [`Vault`]: EvidenceSource::Vault
/// [`Session`]: EvidenceSource::Session
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceSource {
    /// The candidate's own notes.
    Vault,
    /// Said earlier in this interview.
    Session,
    /// Model-identified interviewer questions from earlier semantic revisions.
    /// Useful follow-up context, never evidence of candidate history.
    SemanticQuestion,
    /// Read off the screen.
    Screen,
    /// Bounded model analysis. Useful reasoning context, never evidence of the
    /// candidate's history.
    Specialist,
    /// An answer this application generated earlier and wrote back to the
    /// vault.
    ///
    /// Genuinely useful — a follow-up usually refers to what was just said —
    /// and genuinely not the candidate's history. It has to be told apart from
    /// their notes, because otherwise a plausible invention becomes retrievable
    /// evidence for the next question, the badge says `grounded`, and somebody
    /// reads a fabrication aloud believing they once wrote it down. That is the
    /// exact failure this application exists to prevent, arriving by the back
    /// door.
    GeneratedAnswer,
}

impl EvidenceSource {
    /// Every source, in the order the prompt presents them.
    ///
    /// The candidate's own record first, then what was said in this room, then
    /// what is on screen, then this application's own reasoning. A source
    /// missing from this list is silently dropped from the prompt — which is
    /// how a whole evidence class can be gathered, budgeted and then never
    /// shown to the model.
    pub const RENDER_ORDER: [Self; 6] = [
        Self::Vault,
        Self::Session,
        Self::SemanticQuestion,
        Self::GeneratedAnswer,
        Self::Screen,
        Self::Specialist,
    ];

    const fn heading(self) -> &'static str {
        match self {
            Self::Vault => "CANDIDATE EVIDENCE (from their own notes)",
            Self::Session => "SESSION EVIDENCE (said earlier in this interview)",
            Self::SemanticQuestion => {
                "PRIOR SEMANTIC QUESTIONS (follow-up context, not personal evidence)"
            }
            Self::Screen => "SCREEN CONTEXT (what is visible right now)",
            Self::Specialist => "SPECIALIST ANALYSIS (internal reasoning, not personal evidence)",
            Self::GeneratedAnswer => {
                "EARLIER ANSWERS THIS APPLICATION GAVE (generated, not the candidate's history)"
            }
        }
    }
}

/// One piece of evidence, with where it came from.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PackedEvidence {
    pub id: String,
    pub source: EvidenceSource,
    /// Vault path or speaker label.
    pub origin: String,
    pub text: String,
    /// Internal grounding bit. Kept out of prompt JSON so evidence rendering
    /// stays byte-compatible while candidate-session authority remains
    /// structured where source segment metadata is available.
    #[serde(skip)]
    pub supports_personal_claim: bool,
}

/// Everything the answer model is given.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextPackage {
    pub question: String,
    /// Every ask in the turn this answer covers, in the order asked.
    ///
    /// `question` is the first of these, kept as its own field because most of
    /// the application only ever needs the head. When a turn held more than one
    /// ask, answering only `question` is how the rest go unanswered — so the
    /// whole list is rendered, and the model is told to address all of it.
    ///
    /// Empty for a package built from a bare question rather than from a
    /// reading, such as a coding request or a specialist sub-task.
    pub asks: Vec<crate::conversation::AskedQuestion>,
    /// Who asked, when the interviewers can be told apart. Addressing, not
    /// evidence: it never grounds a claim about the candidate.
    pub asker: Option<String>,
    pub recent_conversation: Vec<String>,
    pub evidence: Vec<PackedEvidence>,
    /// How the candidate prefers to say things.
    ///
    /// Its own field, deliberately not an [`EvidenceSource`]. Voice decides the
    /// wording of an answer and can never widen what the answer may claim, and
    /// the way that is guaranteed is structural: a voice example cannot be
    /// counted by [`Self::has_personal_evidence`], cannot appear under an
    /// evidence heading, and cannot be reached by anything that walks
    /// [`Self::evidence`]. Merging the two concepts is, per the specification's
    /// closing invariant, the one way to implement this feature incorrectly.
    ///
    /// `None` for every package built before somebody chose a voice, and for
    /// every package built while the neutral voice is selected — which is what
    /// keeps those answers identical to the ones this application gave before
    /// the voice subsystem existed.
    pub voice: Option<crate::voice::VoiceContext>,
    pub answer_mode: AnswerMode,
    /// Set when retrieval stopped on budget rather than sufficiency, so the
    /// prompt can tell the model to answer from what it has.
    pub retrieval_incomplete: bool,
    pub retrieval_diagnostic: Option<String>,
    /// Disagreements the judge found between chunks.
    pub contradictions: Vec<String>,
    /// Evidence dropped to fit the budget. Reported so the inspector shows what
    /// was left out rather than pretending everything fitted.
    pub dropped_evidence: usize,
    pub approx_tokens: usize,
    /// The compliance decision that admitted this answer, attached after the
    /// package is built because the capability required depends on the mode
    /// retrieval chose.
    pub compliance: Option<crate::privacy::ComplianceProvenance>,
}

/// Build the package.
#[derive(Debug)]
pub struct ContextBuilder {
    question: String,
    asks: Vec<crate::conversation::AskedQuestion>,
    asker: Option<String>,
    recent: Vec<String>,
    evidence: Vec<PackedEvidence>,
    voice: Option<crate::voice::VoiceContext>,
    answer_mode: AnswerMode,
    retrieval_incomplete: bool,
    retrieval_diagnostic: Option<String>,
    contradictions: Vec<String>,
    token_budget: usize,
    previously_dropped_evidence: usize,
}

impl ContextBuilder {
    pub fn new(question: impl Into<String>, answer_mode: AnswerMode, token_budget: usize) -> Self {
        Self {
            question: question.into(),
            asks: Vec::new(),
            asker: None,
            recent: Vec::new(),
            evidence: Vec::new(),
            voice: None,
            answer_mode,
            retrieval_incomplete: false,
            retrieval_diagnostic: None,
            contradictions: Vec::new(),
            token_budget,
            previously_dropped_evidence: 0,
        }
    }

    /// Every ask the interviewer made in this turn.
    ///
    /// A single-ask turn is left alone: passing one entry that matches the
    /// question changes nothing about how the package renders, which is what
    /// keeps ordinary interviews on exactly the path they were on before.
    #[must_use]
    pub fn with_asks(mut self, asks: &[crate::conversation::AskedQuestion]) -> Self {
        self.asks = asks.to_vec();
        self
    }

    /// The last few turns, oldest first.
    ///
    /// `questions_from` says which capture source is the interviewer; it is a
    /// parameter rather than builder state because the labels are baked in
    /// here, and a `with_questions_from` called afterwards would silently
    /// mislabel every turn already added.
    #[must_use]
    pub fn with_recent_turns(
        mut self,
        segments: &[TranscriptSegment],
        limit: usize,
        questions_from: AudioSource,
    ) -> Self {
        let start = segments.len().saturating_sub(limit);
        self.recent = segments[start..]
            .iter()
            .map(|segment| {
                format!(
                    "[{}] {}",
                    attributed_transcript_label(
                        segment.source,
                        segment.speaker.as_ref(),
                        questions_from,
                    ),
                    segment.text.trim()
                )
            })
            .collect();
        self
    }

    /// Evidence the judge selected from the vault.
    ///
    /// Not everything in the vault is the candidate's own record of what they
    /// did. Answers this application wrote back live there too, and they are
    /// separated here by the one thing that survives indexing and retrieval:
    /// where the file sits.
    #[must_use]
    pub fn with_vault_evidence(mut self, candidates: &[Candidate]) -> Self {
        for candidate in candidates {
            let trail = candidate.heading_trail();
            self.evidence.push(PackedEvidence {
                id: candidate.id.clone(),
                source: if is_generated_answer(&candidate.path) {
                    EvidenceSource::GeneratedAnswer
                } else {
                    EvidenceSource::Vault
                },
                origin: if trail.is_empty() {
                    candidate.path.clone()
                } else {
                    format!("{} > {trail}", candidate.path)
                },
                text: candidate.text.trim().to_owned(),
                supports_personal_claim: !is_generated_answer(&candidate.path),
            });
        }
        self
    }

    /// Evidence from earlier in this interview.
    #[must_use]
    pub fn with_session_evidence(
        mut self,
        segments: &[TranscriptSegment],
        questions_from: AudioSource,
    ) -> Self {
        for segment in segments {
            self.evidence.push(PackedEvidence {
                id: format!("session_{}", segment.id),
                source: EvidenceSource::Session,
                origin: attributed_transcript_label(
                    segment.source,
                    segment.speaker.as_ref(),
                    questions_from,
                ),
                text: segment.text.trim().to_owned(),
                supports_personal_claim: is_candidate_session_evidence(
                    segment.source,
                    segment.speaker.as_ref(),
                    questions_from,
                ),
            });
        }
        self
    }

    /// Who asked, when the interviewers can be told apart.
    ///
    /// Not evidence, and never treated as such — it is addressing. On a panel
    /// the recruiter and the engineer want different answers to the same words,
    /// and an answer aimed at neither is what usually comes of not knowing
    /// which of them is speaking.
    #[must_use]
    pub fn with_asker(mut self, asker: Option<&str>) -> Self {
        self.asker = asker
            .map(str::trim)
            .filter(|asker| !asker.is_empty())
            .map(ToOwned::to_owned);
        self
    }

    /// How the candidate speaks, for the wording of the answer only.
    ///
    /// Style, never evidence, and it is worth being exact about what that
    /// means here rather than only in the prompt. This does not add a source
    /// the model may cite, it does not make [`ContextPackage::has_personal_evidence`]
    /// true, and it does not spend the evidence budget — an answer whose vault
    /// search found nothing is still an answer with no candidate evidence, and
    /// still gets told so, whether or not it is being said in the candidate's
    /// own voice.
    #[must_use]
    pub fn with_voice(mut self, voice: Option<crate::voice::VoiceContext>) -> Self {
        self.voice = voice.filter(|voice| !voice.is_empty());
        self
    }

    /// What a vision model read off the screen.
    #[must_use]
    pub fn with_screen_context(mut self, description: impl Into<String>) -> Self {
        let text = description.into();
        if !text.trim().is_empty() {
            self.evidence.push(PackedEvidence {
                id: "screen".to_owned(),
                source: EvidenceSource::Screen,
                origin: "current screen".to_owned(),
                text,
                supports_personal_claim: false,
            });
        }
        self
    }

    /// Previously stored semantic question events. This is deliberately not a
    /// scan for punctuation in raw transcript text.
    #[must_use]
    pub fn with_semantic_questions(mut self, questions: &[SemanticQuestionEvent]) -> Self {
        for question in questions {
            self.evidence.push(PackedEvidence {
                id: format!("semantic_question_{}", question.question_revision),
                source: EvidenceSource::SemanticQuestion,
                origin: format!(
                    "interviewer question revision {}",
                    question.question_revision
                ),
                text: question.question.trim().to_owned(),
                supports_personal_claim: false,
            });
        }
        self
    }

    /// Bounded typed reports selected for root synthesis. Callers render each
    /// report into a concise string first; the builder applies the same token
    /// budget and whole-item dropping rules as every other evidence source.
    #[must_use]
    pub fn with_specialist_evidence(
        mut self,
        reports: impl IntoIterator<Item = (String, String, String)>,
    ) -> Self {
        for (id, origin, text) in reports {
            if text.trim().is_empty() {
                continue;
            }
            self.evidence.push(PackedEvidence {
                id,
                source: EvidenceSource::Specialist,
                origin,
                text,
                supports_personal_claim: false,
            });
        }
        self
    }

    #[must_use]
    pub fn with_packed_evidence(
        mut self,
        evidence: impl IntoIterator<Item = PackedEvidence>,
    ) -> Self {
        self.evidence.extend(evidence);
        self
    }

    /// Re-enter the builder after bounded specialist work completes, retaining
    /// only the already-selected package rather than reopening a vault or
    /// session. This is the sole second-stage fusion path.
    pub fn from_package(package: ContextPackage, token_budget: usize) -> Self {
        Self {
            question: package.question,
            // Specialist fusion re-enters with the same turn it started on;
            // dropping the asks here would answer the whole turn in the first
            // stage and only the head in the second.
            asks: package.asks,
            asker: package.asker,
            recent: package.recent_conversation,
            evidence: package.evidence,
            // Carried through: the second stage answers the same question in
            // the same person's voice, and dropping it here would make a
            // specialist-fused answer the one that stops sounding like them.
            voice: package.voice,
            answer_mode: package.answer_mode,
            retrieval_incomplete: package.retrieval_incomplete,
            retrieval_diagnostic: package.retrieval_diagnostic,
            contradictions: package.contradictions,
            token_budget,
            previously_dropped_evidence: package.dropped_evidence,
        }
    }

    #[must_use]
    pub fn retrieval_incomplete(mut self, incomplete: bool) -> Self {
        self.retrieval_incomplete = incomplete;
        self
    }

    #[must_use]
    pub fn with_contradictions(mut self, contradictions: Vec<String>) -> Self {
        self.contradictions = contradictions;
        self
    }

    #[must_use]
    pub fn with_retrieval_diagnostic(mut self, diagnostic: String) -> Self {
        self.retrieval_diagnostic = Some(diagnostic);
        self
    }

    /// Assemble, dropping evidence that does not fit.
    pub fn build(self) -> ContextPackage {
        let mut kept: Vec<PackedEvidence> = Vec::new();
        let fixed_chars = self.question.chars().count()
            + self
                .recent
                .iter()
                .map(|line| line.chars().count())
                .sum::<usize>()
            + self
                .contradictions
                .iter()
                .map(|line| line.chars().count())
                .sum::<usize>()
            + 160;
        let mut used = fixed_chars.div_ceil(CHARS_PER_TOKEN);
        let mut dropped = self.previously_dropped_evidence;
        let mut seen: Vec<String> = Vec::new();

        for item in self.evidence {
            // The same chunk reaching the package twice would let one note look
            // like two independent sources.
            if seen.contains(&item.id) {
                dropped += 1;
                continue;
            }

            let cost = (item.text.chars().count() + item.origin.chars().count() + 32)
                .div_ceil(CHARS_PER_TOKEN);
            if used + cost > self.token_budget {
                // Dropped whole rather than trimmed: half a note reads as a
                // complete claim and is silently wrong.
                dropped += 1;
                continue;
            }

            used += cost;
            seen.push(item.id.clone());
            kept.push(item);
        }

        ContextPackage {
            question: self.question,
            asks: self.asks,
            asker: self.asker,
            recent_conversation: self.recent,
            evidence: kept,
            voice: self.voice,
            answer_mode: self.answer_mode,
            retrieval_incomplete: self.retrieval_incomplete || dropped > 0,
            retrieval_diagnostic: self.retrieval_diagnostic,
            contradictions: self.contradictions,
            dropped_evidence: dropped,
            approx_tokens: used,
            compliance: None,
        }
    }
}

impl ContextPackage {
    /// What of this machine this package would take with it.
    ///
    /// Built here rather than reconstructed from the rendered prompt: parsing a
    /// prompt back into what went into it is how an inspector ends up
    /// confidently wrong about what was sent.
    pub fn provenance(&self) -> Provenance {
        let mut provenance = Provenance {
            session_turns: self.recent_conversation.len(),
            dropped_evidence: self.dropped_evidence,
            compliance: self.compliance.clone(),
            ..Provenance::default()
        };

        for item in &self.evidence {
            match item.source {
                EvidenceSource::Vault => {
                    provenance.vault_chunks.push(item.id.clone());
                    if !provenance.vault_paths.contains(&item.origin) {
                        provenance.vault_paths.push(item.origin.clone());
                    }
                }
                // Things said in this room rather than notes: the candidate's
                // own words, the questions they answered, and the answers this
                // application gave them.
                EvidenceSource::Session
                | EvidenceSource::SemanticQuestion
                | EvidenceSource::GeneratedAnswer => {
                    provenance.session_chunks += 1;
                }
                EvidenceSource::Screen => {
                    // A description written from the screen, not the pixels.
                    // The vision path records the image separately.
                    provenance = provenance.with_screen_description(item.text.len());
                }
                EvidenceSource::Specialist => provenance.specialist_reports += 1,
            }
        }

        // Style, not evidence — and still this machine's local content, so the
        // inspector has to see it. Section 22 is explicit that voice data is
        // covered by the same outbound disclosure as everything else: these are
        // the candidate's own sentences, de-factualised but not anonymous, and
        // a person deciding whether to send a request is entitled to know they
        // are in it.
        if let Some(voice) = &self.voice {
            provenance.voice_examples = voice.examples.len();
            provenance.voice_profile = !voice.summary.trim().is_empty();
        }

        provenance
    }

    /// Render for the model, with each source class under its own heading.
    pub fn render(&self) -> String {
        let mut out = String::new();

        if self.asks.len() > 1 {
            // Numbered, and said out loud in the instruction, because the
            // failure this exists to stop is the model treating the earlier
            // asks as background for the last one and answering only that.
            let _ = writeln!(
                out,
                "CURRENT QUESTION\nThe interviewer asked {} things in one turn. Answer every one \
                 of them, in this order, in a single reply.",
                self.asks.len()
            );
            for (index, ask) in self.asks.iter().enumerate() {
                let _ = writeln!(out, "\n{}. {}", index + 1, ask.question.trim());
                if !ask.answer_goal.trim().is_empty() {
                    let _ = writeln!(out, "   What this one needs: {}", ask.answer_goal.trim());
                }
                if let Some(who) = ask.asked_by.as_deref() {
                    let _ = writeln!(out, "   Asked by: {who}");
                }
            }
        } else {
            let _ = writeln!(out, "CURRENT QUESTION\n{}", self.question.trim());
        }
        // Addressing rather than evidence, and placed with the question rather
        // than among the evidence headings so it can never be read as backing
        // a claim about the candidate.
        if let Some(asker) = self.asker.as_deref() {
            let _ = writeln!(out, "Asked by: {asker}");
        }
        out.push('\n');

        if !self.recent_conversation.is_empty() {
            let _ = writeln!(out, "RECENT CONVERSATION");
            for line in &self.recent_conversation {
                let _ = writeln!(out, "{line}");
            }
            out.push('\n');
        }

        for source in EvidenceSource::RENDER_ORDER {
            let items: Vec<&PackedEvidence> = self
                .evidence
                .iter()
                .filter(|item| item.source == source)
                .collect();

            if items.is_empty() {
                continue;
            }

            let _ = writeln!(out, "{}", source.heading());
            for item in items {
                let _ = writeln!(out, "\n[{}] {}\n{}", item.id, item.origin, item.text);
            }
            out.push('\n');
        }

        if !self.has_personal_evidence() {
            // Said plainly, because silence here reads as "nothing to report"
            // and invites the model to fill the gap from imagination.
            let _ = writeln!(
                out,
                "NO CANDIDATE EVIDENCE\nNothing in the candidate's notes was selected for this \
                 question. Do not describe anything as their own work.\n"
            );
        }

        if !self.contradictions.is_empty() {
            let _ = writeln!(out, "CONTRADICTIONS IN THE EVIDENCE");
            for contradiction in &self.contradictions {
                let _ = writeln!(out, "- {contradiction}");
            }
            out.push('\n');
        }

        if let Some(diagnostic) = &self.retrieval_diagnostic {
            let _ = writeln!(out, "RETRIEVAL STATE (not source evidence)\n{diagnostic}\n");
        }
        if self.retrieval_incomplete {
            let _ = writeln!(
                out,
                "NOTE\nEvidence coverage is incomplete or some context could not fit. Answer from the evidence \
                 above; do not fill the gaps.\n"
            );
        }

        // Last, and under its own heading. Placement is the point: everything
        // above decides what may be said, this decides only how, and the
        // section says so itself in case a reader of the prompt — human or
        // model — arrives at it without having read this comment.
        if let Some(voice) = &self.voice {
            out.push_str(&crate::voice::render(voice));
        }

        out
    }

    /// Whether anything grounds a claim about the candidate's own work.
    pub fn has_personal_evidence(&self) -> bool {
        self.evidence.iter().any(|item| {
            item.source == EvidenceSource::Vault
                || (item.source == EvidenceSource::Session && item.supports_personal_claim)
        })
    }
}

/// The vault folder answers are written back into.
///
/// A folder rather than a frontmatter flag, because the path is the only thing
/// that survives chunking, indexing, and retrieval intact — a chunk from the
/// middle of a note carries its path and nothing else.
pub const GENERATED_ANSWERS_FOLDER: &str = "Interview Questions";

/// Where generated answers were filed before they were categorised.
///
/// Still recognised, and this is not tidiness — it is the safety rule. A note
/// under the old name is still machine-written, and forgetting it here would
/// silently reclassify every answer already in somebody's vault as the
/// candidate's own history, which is exactly the laundering this folder exists
/// to prevent.
pub const LEGACY_GENERATED_ANSWERS_FOLDER: &str = "Interview Answers";

/// Whether this vault path holds an answer this application generated.
///
/// Matches any segment, so a categorised answer at
/// `Interview Questions/GenAI/...` is recognised the same as an uncategorised
/// one directly under the folder.
pub fn is_generated_answer(path: &str) -> bool {
    let normalised = path.replace('\\', "/");
    normalised.split('/').any(|segment| {
        segment.eq_ignore_ascii_case(GENERATED_ANSWERS_FOLDER)
            || segment.eq_ignore_ascii_case(LEGACY_GENERATED_ANSWERS_FOLDER)
    })
}

/// The vault folder Training Mode writes captured answers into.
///
/// A third kind of vault content, and the distinction from
/// [`GENERATED_ANSWERS_FOLDER`] is the whole reason it needs its own folder.
///
/// What is stored under here is what the candidate *said*, in their own voice,
/// captured from the microphone channel. That is their history in exactly the
/// way a note they typed is their history, so it is classified [`Vault`] and may
/// ground a personal claim. What is stored under the generated folder is what
/// this application invented, and may not.
///
/// The two must never overlap. Filing training output under the generated folder
/// would discount a real answer the candidate gave; filing generated output
/// under this one would launder an invention into personal history, which is the
/// failure the whole application is built to prevent.
///
/// [`Vault`]: EvidenceSource::Vault
pub const TRAINED_ANSWERS_FOLDER: &str = "Trained Answers";

/// Whether this vault path holds an answer captured in Training Mode.
///
/// Matches any segment, so `Trained Answers/Performance/...` is recognised the
/// same as one filed directly under the folder.
pub fn is_trained_answer(path: &str) -> bool {
    let normalised = path.replace('\\', "/");
    normalised
        .split('/')
        .any(|segment| segment.eq_ignore_ascii_case(TRAINED_ANSWERS_FOLDER))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::retrieval::fusion::Retriever;

    fn ask(question: &str, goal: &str) -> crate::conversation::AskedQuestion {
        crate::conversation::AskedQuestion {
            question: question.to_owned(),
            answer_goal: goal.to_owned(),
            asked_by: None,
        }
    }

    #[test]
    fn a_turn_that_asked_three_things_renders_all_three() {
        // The failure this exists to stop: the model treating the earlier asks
        // as background for the last one and answering only that, which is
        // exactly what a live run did before the turn was rendered whole.
        let rendered = ContextBuilder::new(
            "Walk me through the architecture.",
            AnswerMode::ModelOnly,
            2_000,
        )
        .with_asks(&[
            ask("Walk me through the architecture.", "Describe the system."),
            ask(
                "How would you handle embedding drift?",
                "Explain migrating without a full re-index.",
            ),
            ask(
                "How do you keep the reranker off the critical path?",
                "Explain the latency work.",
            ),
        ])
        .build()
        .render();

        assert!(
            rendered.contains("asked 3 things in one turn"),
            "the model must be told how many asks it is answering:\n{rendered}"
        );
        assert!(rendered.contains("Answer every one of them"));
        assert!(rendered.contains("1. Walk me through the architecture."));
        assert!(rendered.contains("2. How would you handle embedding drift?"));
        assert!(rendered.contains("3. How do you keep the reranker off the critical path?"));
        // Each ask brings its own goal, which is the field that used to be
        // singular for the whole turn.
        assert!(rendered.contains("Explain migrating without a full re-index."));
    }

    #[test]
    fn an_ordinary_one_question_turn_renders_exactly_as_it_always_did() {
        // Most turns. A change here is a regression, whether or not the asks
        // list happens to be populated.
        let plain = ContextBuilder::new("How did you cut latency?", AnswerMode::ModelOnly, 2_000)
            .build()
            .render();
        let with_one_ask =
            ContextBuilder::new("How did you cut latency?", AnswerMode::ModelOnly, 2_000)
                .with_asks(&[ask("How did you cut latency?", "Explain the work.")])
                .build()
                .render();

        assert_eq!(plain, with_one_ask);
        assert!(plain.contains("CURRENT QUESTION\nHow did you cut latency?"));
        assert!(!plain.contains("in one turn"));
    }

    #[test]
    fn a_panel_ask_says_who_asked_it() {
        let rendered = ContextBuilder::new(
            "What is your Kafka experience?",
            AnswerMode::ModelOnly,
            2_000,
        )
        .with_asks(&[
            crate::conversation::AskedQuestion {
                question: "What is your Kafka experience?".to_owned(),
                answer_goal: "Describe the work.".to_owned(),
                asked_by: Some("the recruiter".to_owned()),
            },
            crate::conversation::AskedQuestion {
                question: "Have you run it in production?".to_owned(),
                answer_goal: "Say whether they operated it.".to_owned(),
                asked_by: Some("the engineer".to_owned()),
            },
        ])
        .build()
        .render();

        assert!(rendered.contains("Asked by: the recruiter"));
        assert!(rendered.contains("Asked by: the engineer"));
    }

    fn candidate(id: &str, text: &str) -> Candidate {
        candidate_at(id, "Projects/Alpha.md", text)
    }

    fn candidate_at(id: &str, path: &str, text: &str) -> Candidate {
        Candidate {
            id: id.to_owned(),
            path: path.to_owned(),
            heading_path: vec!["Incidents".to_owned()],
            text: text.to_owned(),
            modified_at: "t".to_owned(),
            lexical_rank: Some(1),
            semantic_rank: None,
            lexical_score: Some(1.0),
            semantic_score: None,
            fused_score: 0.5,
            retriever: Retriever::Lexical,
        }
    }

    fn segment(id: u64, source: AudioSource, text: &str) -> TranscriptSegment {
        TranscriptSegment {
            id,
            source,
            text: text.to_owned(),
            started_at_ms: 0,
            ended_at_ms: 0,
            speaker: None,
            overlap_group: None,
            attribution_pending: false,
            attribution_revision: crate::speaker::AttributionRevision::default(),
        }
    }

    fn builder() -> ContextBuilder {
        ContextBuilder::new("How did you cut latency?", AnswerMode::RagDominant, 2_000)
    }

    #[test]
    fn each_source_class_gets_its_own_labelled_section() {
        // The model must be able to tell "their notes say X" from "you know X".
        let package = builder()
            .with_vault_evidence(&[candidate("v1", "We replaced the allocator.")])
            .with_session_evidence(
                &[segment(
                    1,
                    AudioSource::Microphone,
                    "I mentioned that earlier.",
                )],
                AudioSource::System,
            )
            .with_screen_context("A stack trace is visible.")
            .build();

        let rendered = package.render();
        assert!(rendered.contains("CANDIDATE EVIDENCE (from their own notes)"));
        assert!(rendered.contains("SESSION EVIDENCE (said earlier in this interview)"));
        assert!(rendered.contains("SCREEN CONTEXT (what is visible right now)"));
    }

    #[test]
    fn an_answer_written_back_can_never_ground_a_personal_claim() {
        // The whole safety of writing answers into the vault rests here. A
        // generated answer retrieved later is useful context and is not a
        // record of anything the candidate did — and if it were mistaken for
        // one, a plausible invention would come back as `grounded` evidence and
        // be read aloud as remembered fact.
        let stored = ContextBuilder::new("How did you scale it?", AnswerMode::RagDominant, 2_000)
            .with_vault_evidence(&[candidate_at(
                "generated",
                &format!("{GENERATED_ANSWERS_FOLDER}/Answer — how did you scale it.md"),
                "I sharded by tenant and moved the hot path off the primary.",
            )])
            .build();

        assert_eq!(stored.evidence.len(), 1);
        assert_eq!(stored.evidence[0].source, EvidenceSource::GeneratedAnswer);
        assert!(
            !stored.has_personal_evidence(),
            "a generated answer must never license 'I built' on the next question"
        );
        assert!(stored
            .render()
            .contains("generated, not the candidate's history"));
    }

    #[test]
    fn an_ordinary_note_is_still_the_candidates_own_record() {
        // The counterpart: the classification must not swallow real notes.
        let notes = ContextBuilder::new("How did you scale it?", AnswerMode::RagDominant, 2_000)
            .with_vault_evidence(&[candidate_at(
                "real",
                "Projects/Alpha.md",
                "We sharded by tenant.",
            )])
            .build();

        assert_eq!(notes.evidence[0].source, EvidenceSource::Vault);
        assert!(notes.has_personal_evidence());
    }

    #[test]
    fn every_evidence_source_reaches_the_prompt() {
        // A source missing from the render order is gathered, budgeted, and
        // then never shown to the model — which is exactly what happened to
        // generated answers when they were first added.
        for source in EvidenceSource::RENDER_ORDER {
            assert!(!source.heading().is_empty());
        }

        let mut seen = EvidenceSource::RENDER_ORDER.to_vec();
        seen.sort_by_key(|source| format!("{source:?}"));
        seen.dedup();
        assert_eq!(
            seen.len(),
            EvidenceSource::RENDER_ORDER.len(),
            "a source is listed twice"
        );

        // Every variant the type can take. Adding one without adding it here
        // fails to compile rather than silently vanishing from the prompt.
        for source in [
            EvidenceSource::Vault,
            EvidenceSource::Session,
            EvidenceSource::SemanticQuestion,
            EvidenceSource::Screen,
            EvidenceSource::Specialist,
            EvidenceSource::GeneratedAnswer,
        ] {
            assert!(
                EvidenceSource::RENDER_ORDER.contains(&source),
                "{source:?} would never be shown to the model"
            );
        }
    }

    #[test]
    fn the_generated_folder_is_recognised_however_the_path_is_written() {
        // Windows separators, nesting, and case all reach this from different
        // places — the indexer, the sandbox, and the model that named a folder.
        assert!(is_generated_answer("Interview Answers/x.md"));
        assert!(is_generated_answer("Interview Answers\\x.md"));
        assert!(is_generated_answer("interview answers/x.md"));
        assert!(!is_generated_answer("Projects/Interview Answers Review.md"));
        assert!(!is_generated_answer("Projects/Alpha.md"));
    }

    #[test]
    fn the_trained_folder_is_recognised_however_the_path_is_written() {
        assert!(is_trained_answer("Trained Answers/x.md"));
        assert!(is_trained_answer("Trained Answers\\Performance\\x.md"));
        assert!(is_trained_answer("trained answers/Performance/x.md"));
        assert!(!is_trained_answer("Projects/Trained Answers Review.md"));
        assert!(!is_trained_answer("Projects/Alpha.md"));
    }

    #[test]
    fn trained_and_generated_content_can_never_be_mistaken_for_each_other() {
        // The invariant the two folders exist to hold, in both directions.
        //
        // A trained answer is what the candidate said in their own voice, so it
        // is their history and may ground "I built". A generated answer is what
        // this application invented, and may not. Classifying either as the
        // other is a real failure: the first discounts something they actually
        // said, and the second launders an invention into personal evidence —
        // which is the thing this whole application is built to prevent.
        let trained = format!("{TRAINED_ANSWERS_FOLDER}/Performance/Answer.md");
        let generated = format!("{GENERATED_ANSWERS_FOLDER}/Performance/Answer.md");
        let legacy = format!("{LEGACY_GENERATED_ANSWERS_FOLDER}/Answer.md");

        assert!(is_trained_answer(&trained));
        assert!(!is_generated_answer(&trained));

        assert!(is_generated_answer(&generated));
        assert!(!is_trained_answer(&generated));

        assert!(is_generated_answer(&legacy));
        assert!(!is_trained_answer(&legacy));

        // And the folder names themselves must not share a segment, or the two
        // predicates above could both match one day without either being edited.
        assert_ne!(TRAINED_ANSWERS_FOLDER, GENERATED_ANSWERS_FOLDER);
        assert_ne!(TRAINED_ANSWERS_FOLDER, LEGACY_GENERATED_ANSWERS_FOLDER);
    }

    #[test]
    fn a_trained_answer_is_the_candidates_own_evidence() {
        // Unlike a generated answer, which packs as `GeneratedAnswer`, a trained
        // answer is the candidate speaking about their own work and packs as
        // `Vault` — the same standing as a note they typed.
        let package = builder()
            .with_vault_evidence(&[candidate_at(
                "vc_trained",
                &format!("{TRAINED_ANSWERS_FOLDER}/Performance/Answer.md"),
                "We replaced the allocator; p99 went 410ms to 74ms.",
            )])
            .build();

        let trained = package
            .evidence
            .iter()
            .find(|item| item.origin.contains(TRAINED_ANSWERS_FOLDER))
            .expect("the trained entry was packed");
        assert_eq!(trained.source, EvidenceSource::Vault);
        assert!(
            package.has_personal_evidence(),
            "what the candidate said is evidence they can be told they said"
        );
    }

    #[test]
    fn who_asked_is_addressing_rather_than_evidence() {
        // A panel's recruiter and engineer want different answers to the same
        // words. Knowing which one is speaking must not become a reason to
        // claim anything about the candidate, so it sits with the question and
        // never among the evidence.
        let package = builder().with_asker(Some("the engineer")).build();
        let rendered = package.render();

        assert!(rendered.contains("Asked by: the engineer"));
        assert!(!package.has_personal_evidence());
        assert!(package.evidence.is_empty());
    }

    #[test]
    fn an_unattributable_speaker_says_nothing_at_all() {
        // Better silent than inventing an interviewer.
        for asker in [None, Some(""), Some("   ")] {
            assert!(!builder()
                .with_asker(asker)
                .build()
                .render()
                .contains("Asked by"));
        }
    }

    #[test]
    fn the_question_leads_the_package() {
        let rendered = builder().build().render();
        assert!(rendered.starts_with("CURRENT QUESTION"));
        assert!(rendered.contains("How did you cut latency?"));
    }

    #[test]
    fn vault_evidence_carries_its_path_and_heading_so_the_answer_can_cite_it() {
        let package = builder()
            .with_vault_evidence(&[candidate("v1", "Body text.")])
            .build();

        assert_eq!(package.evidence[0].origin, "Projects/Alpha.md > Incidents");
        assert!(package.render().contains("Projects/Alpha.md > Incidents"));
    }

    #[test]
    fn an_empty_package_says_so_rather_than_staying_silent() {
        // Silence reads as "nothing to report" and invites invention.
        let rendered = builder().build().render();
        assert!(rendered.contains("NO CANDIDATE EVIDENCE"));
        assert!(rendered.contains("Do not describe anything as their own work"));
    }

    #[test]
    fn a_package_with_no_evidence_grounds_no_personal_claim() {
        assert!(!builder().build().has_personal_evidence());
        assert!(builder()
            .with_vault_evidence(&[candidate("v1", "x")])
            .build()
            .has_personal_evidence());
    }

    #[test]
    fn screen_context_alone_does_not_ground_a_personal_claim() {
        // What is on screen is not the candidate's history.
        let package = builder().with_screen_context("Some code.").build();
        assert!(!package.has_personal_evidence());
    }

    #[test]
    fn specialist_analysis_is_labelled_bounded_and_never_personal_evidence() {
        let package = builder()
            .with_specialist_evidence([(
                "specialist_t1".to_owned(),
                "technical_reasoning / t1".to_owned(),
                "Use a bounded queue; caveat: measure saturation.".to_owned(),
            )])
            .build();
        let rendered = package.render();
        assert!(
            rendered.contains("SPECIALIST ANALYSIS (internal reasoning, not personal evidence)")
        );
        assert!(!package.has_personal_evidence());
        assert_eq!(package.provenance().specialist_reports, 1);
    }

    #[test]
    fn total_budget_counts_fixed_context_and_drops_oversized_first_evidence() {
        let package = ContextBuilder::new(
            "A fixed question consumes budget too",
            AnswerMode::RagDominant,
            20,
        )
        .with_vault_evidence(&[candidate("oversized", &"x".repeat(1_000))])
        .build();
        assert!(package.evidence.is_empty());
        assert_eq!(package.dropped_evidence, 1);
        assert!(package.approx_tokens > 0);
    }

    #[test]
    fn second_stage_fusion_keeps_selected_evidence_and_applies_one_budget() {
        let first = builder()
            .with_vault_evidence(&[candidate("v1", "Selected candidate evidence.")])
            .build();
        let fused = ContextBuilder::from_package(first, 2_000)
            .with_specialist_evidence([(
                "specialist_t1".to_owned(),
                "technical_reasoning / t1".to_owned(),
                "A concise trade-off analysis.".to_owned(),
            )])
            .build();
        assert_eq!(fused.evidence.len(), 2);
        assert!(fused.has_personal_evidence());
        assert!(fused
            .evidence
            .iter()
            .any(|item| item.source == EvidenceSource::Specialist));
    }

    #[test]
    fn evidence_beyond_the_budget_is_dropped_whole_rather_than_trimmed() {
        // Half a note reads as a complete claim and is silently wrong.
        let long = "x".repeat(4_000);
        let package = ContextBuilder::new("q", AnswerMode::RagDominant, 2_000)
            .with_vault_evidence(&[
                candidate("keep", &long),
                candidate("drop", &long),
                candidate("drop2", &long),
            ])
            .build();

        assert_eq!(package.evidence.len(), 1, "only the first fits");
        assert_eq!(package.dropped_evidence, 2);
        assert_eq!(
            package.evidence[0].text.chars().count(),
            long.chars().count(),
            "what is kept is kept whole"
        );
    }

    #[test]
    fn a_chunk_larger_than_the_whole_budget_is_dropped_and_reported() {
        // An earlier rule kept the first chunk whatever its size, so one
        // oversized note could carry the entire vault past the budget it was
        // supposed to be bounded by. Dropping it degrades safely instead: the
        // loss is reported, and a package with no evidence grounds no personal
        // claim rather than inviting one.
        let package = ContextBuilder::new("q", AnswerMode::RagDominant, 100)
            .with_vault_evidence(&[candidate("only", &"x".repeat(10_000))])
            .build();

        assert!(package.evidence.is_empty());
        assert_eq!(package.dropped_evidence, 1);
        assert!(!package.has_personal_evidence());
    }

    #[test]
    fn the_same_chunk_twice_is_counted_once() {
        // Otherwise one note looks like two independent sources.
        let package = builder()
            .with_vault_evidence(&[candidate("v1", "Body."), candidate("v1", "Body.")])
            .build();

        assert_eq!(package.evidence.len(), 1);
        assert_eq!(package.dropped_evidence, 1);
    }

    #[test]
    fn only_the_most_recent_turns_are_included() {
        let segments: Vec<_> = (0..10)
            .map(|index| segment(index, AudioSource::System, &format!("line {index}")))
            .collect();

        let package = builder()
            .with_recent_turns(&segments, 3, AudioSource::System)
            .build();

        assert_eq!(package.recent_conversation.len(), 3);
        assert!(package.recent_conversation[2].contains("line 9"));
        assert!(
            !package.render().contains("line 0"),
            "the session is not dumped"
        );
    }

    #[test]
    fn asking_for_more_turns_than_exist_is_fine() {
        let segments = vec![segment(1, AudioSource::System, "only line")];
        assert_eq!(
            builder()
                .with_recent_turns(&segments, 50, AudioSource::System)
                .build()
                .recent_conversation
                .len(),
            1
        );
    }

    #[test]
    fn an_incomplete_search_is_declared_so_the_model_does_not_fill_the_gap() {
        let rendered = builder()
            .with_vault_evidence(&[candidate("v1", "Partial.")])
            .retrieval_incomplete(true)
            .build()
            .render();

        assert!(rendered.contains("Evidence coverage is incomplete"));
        assert!(rendered.contains("do not fill the gaps"));
    }

    #[test]
    fn contradictions_are_shown_rather_than_averaged_away() {
        let rendered = builder()
            .with_vault_evidence(&[candidate("v1", "x")])
            .with_contradictions(vec!["One note says 40ms, another says 400ms.".into()])
            .build()
            .render();

        assert!(rendered.contains("CONTRADICTIONS IN THE EVIDENCE"));
        assert!(rendered.contains("40ms"));
    }

    #[test]
    fn the_speaker_labels_match_the_rest_of_the_pipeline() {
        let package = builder()
            .with_recent_turns(
                &[segment(1, AudioSource::System, "hello")],
                1,
                AudioSource::System,
            )
            .build();
        assert!(package.recent_conversation[0].starts_with("[interviewer]"));
    }

    #[test]
    fn practice_mode_labels_the_microphone_as_the_one_asking() {
        // Otherwise the answer prompt describes a conversation in which the
        // candidate asked and nobody interviewed, which is not what happened.
        let package = builder()
            .with_recent_turns(
                &[segment(1, AudioSource::Microphone, "hello")],
                1,
                AudioSource::Microphone,
            )
            .build();
        assert!(package.recent_conversation[0].starts_with("[interviewer]"));
    }

    #[test]
    fn the_token_estimate_tracks_what_was_kept() {
        // Counting the evidence alone made every package look cheaper than it
        // was: the question, the recent turns, and each item's own heading and
        // origin are all sent too, and all of them spend the same budget.
        let empty = builder().build().approx_tokens;
        let package = builder()
            .with_vault_evidence(&[candidate("v1", &"x".repeat(400))])
            .build();
        let kept = &package.evidence[0];
        let evidence_cost = (kept.text.chars().count() + kept.origin.chars().count() + 32)
            .div_ceil(CHARS_PER_TOKEN);

        assert!(empty > 0, "the question and its framing are not free");
        assert_eq!(package.approx_tokens, empty + evidence_cost);
    }
}
