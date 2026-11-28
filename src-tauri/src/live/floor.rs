//! Who has the floor in the training duplex.
//!
//! Two GPT-Live sessions talk to each other, and GPT-Live decides for itself
//! when to speak: nothing in its protocol makes it wait for a turn. Left alone,
//! Agent 02 starts answering in the interviewer's first pause and the two talk
//! over each other. The rule this enforces is the one a real interview keeps:
//! **nobody speaks until the other has finished.**
//!
//! ```text
//!  Agent 01 speaks ─► holds the floor ─► its audio flows
//!  Agent 02 speaks meanwhile ─────────► held, in order, not heard by anyone
//!  Agent 01's audio has played out + FLOOR_QUIET_MS of silence ─► floor free
//!  ─► Agent 02's held audio flows, and Agent 02 now holds the floor
//! ```
//!
//! "Finished" is measured on what the other side actually hears: an agent's
//! audio arrives faster than real time and is paced out in 40 ms slices, so it
//! keeps the floor until its last *voiced* audio has played out, not merely
//! while new audio is arriving.
//!
//! Only voiced audio counts. GPT-Live streams its output continuously, the
//! pauses between turns included, so "some bytes arrived" is not "still
//! talking": counting silence kept whoever spoke first on the floor for as
//! long as its stream ran, which held Agent 02's first answer for most of a
//! minute and Agent 01's next question for good.

use std::collections::VecDeque;

use crate::live::inject::level_dbfs;

/// Silence after the last played slice before the floor is free: one second
/// after a finished sentence, two after an unfinished one. An interviewer
/// stops for a breath inside a question; the answer must not start in it.
pub const FLOOR_QUIET_MS: u64 = 1_000;

/// An unfinished sentence keeps the floor this many times longer.
const UNFINISHED_FACTOR: u64 = 2;

/// Below this level an agent's audio is silence as far as turns go. Speech from
/// GPT-Live sits around -30 to -15 dBFS; its streamed pauses are digital
/// silence or close to it.
pub const VOICED_DBFS: f32 = -45.0;

/// Whether a chunk of 24 kHz PCM16 audio has speech in it.
#[must_use]
pub fn voiced(pcm16: &[u8]) -> bool {
    let samples: Vec<f32> = pcm16
        .chunks_exact(2)
        .map(|pair| f32::from(i16::from_le_bytes([pair[0], pair[1]])) / 32_768.0)
        .collect();
    level_dbfs(&samples) >= VOICED_DBFS
}

/// One of the two agents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agent {
    /// Agent 01, the interviewer.
    Interviewer,
    /// Agent 02, the answering candidate.
    Answerer,
}

impl Agent {
    const fn index(self) -> usize {
        match self {
            Self::Interviewer => 0,
            Self::Answerer => 1,
        }
    }

    #[must_use]
    pub const fn other(self) -> Self {
        match self {
            Self::Interviewer => Self::Answerer,
            Self::Answerer => Self::Interviewer,
        }
    }
}

/// Something an agent produced, held while the other has the floor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Held {
    Audio(Vec<u8>),
    Transcript(String),
}

/// The floor, and what the agent without it is waiting to say.
#[derive(Debug)]
pub struct Floor {
    holder: Option<Agent>,
    /// When each agent last had audio arriving or still playing out.
    last_sound_ms: [u64; 2],
    held: [VecDeque<Held>; 2],
    quiet_ms: u64,
    /// Whether each agent's last shown words end a sentence. A pause after an
    /// unfinished sentence is a breath, not the end of a turn.
    finished: [bool; 2],
    /// Whether Agent 01 has been heard yet. The interviewer opens an interview:
    /// until it has spoken, whatever Agent 02 says is dropped, not queued.
    opened: bool,
    /// The silence held since each agent's last held speech, in ms…
    held_pause_ms: [u64; 2],
    /// …and as a count of the silent chunks at the end of what is held.
    held_tail_silent: [usize; 2],
}

/// The longest pause kept inside held speech; anything longer is dropped.
const MAX_HELD_PAUSE_MS: u64 = 700;

/// How long a chunk of 24 kHz mono PCM16 plays.
fn chunk_ms(bytes: &[u8]) -> u64 {
    (bytes.len() as u64 / 2) * 1_000 / u64::from(crate::live::protocol::SAMPLE_RATE)
}

impl Default for Floor {
    fn default() -> Self {
        Self::new(FLOOR_QUIET_MS)
    }
}

impl Floor {
    pub fn new(quiet_ms: u64) -> Self {
        Self {
            holder: None,
            last_sound_ms: [0; 2],
            held: [VecDeque::new(), VecDeque::new()],
            quiet_ms,
            finished: [true; 2],
            opened: false,
            held_pause_ms: [0; 2],
            held_tail_silent: [0; 2],
        }
    }

    pub const fn holder(&self) -> Option<Agent> {
        self.holder
    }

    /// Audio from `agent`: returned to deliver now, or `None` when it was held
    /// or was silence with nothing to carry. `voiced` says whether it has
    /// speech in it ([`voiced`]); silence never takes the floor and never keeps
    /// it.
    pub fn audio(
        &mut self,
        agent: Agent,
        bytes: Vec<u8>,
        voiced: bool,
        now_ms: u64,
    ) -> Option<Vec<u8>> {
        if agent == Agent::Interviewer && voiced {
            self.opened = true;
        }
        if agent == Agent::Answerer && !self.opened {
            return None;
        }
        let mine = self.holder == Some(agent);
        let waiting = !self.held[agent.index()].is_empty();
        if mine || (self.holder.is_none() && !waiting) || (!waiting && self.stale(agent, now_ms)) {
            if voiced {
                self.holder = Some(agent);
                self.last_sound_ms[agent.index()] = now_ms;
            }
            return Some(bytes);
        }
        // Somebody else has the floor, or this agent is already waiting its
        // turn. Speech is held in order; a pause inside held speech is kept up
        // to a natural length so it plays back at its own rhythm, and silence
        // before it carries nothing. Not every pause in full: a "mm-hm" held
        // during a long answer pulled the minute of silence after it into the
        // queue, and that minute was replayed before Agent 01's next question
        // (live training: held=783, the interview stood still for 60 s).
        let index = agent.index();
        if voiced {
            self.held_pause_ms[index] = 0;
            self.held_tail_silent[index] = 0;
            self.held[index].push_back(Held::Audio(bytes));
        } else if waiting {
            let length = chunk_ms(&bytes);
            if self.held_pause_ms[index] + length <= MAX_HELD_PAUSE_MS {
                self.held_pause_ms[index] += length;
                self.held_tail_silent[index] += 1;
                self.held[index].push_back(Held::Audio(bytes));
            }
        }
        None
    }

    /// Transcript from `agent`: shown with its audio, never ahead of it.
    pub fn transcript(&mut self, agent: Agent, delta: String) -> Option<String> {
        if agent == Agent::Answerer && !self.opened {
            return None;
        }
        let waiting = self.holder.is_some_and(|holder| holder != agent)
            || !self.held[agent.index()].is_empty();
        if waiting {
            self.held[agent.index()].push_back(Held::Transcript(delta));
            None
        } else {
            self.note_words(agent, &delta);
            Some(delta)
        }
    }

    /// `agent`'s words were shown (its transcript was not held). Words are
    /// speech whatever the audio level: a voice that comes through quietly
    /// still opens the interview and still holds the floor while it talks.
    /// Without this, Agent 01 below [`VOICED_DBFS`] never "spoke", the floor
    /// never opened, and every answer from Agent 02 was dropped.
    pub fn words(&mut self, agent: Agent, now_ms: u64) {
        if agent == Agent::Interviewer {
            self.opened = true;
        }
        if self.holder.is_none() && self.held[agent.index()].is_empty() {
            self.holder = Some(agent);
        }
        if self.holder == Some(agent) {
            let last = &mut self.last_sound_ms[agent.index()];
            *last = (*last).max(now_ms);
        }
    }

    /// Once per slice. `playing` says whether each agent's last voiced audio
    /// is still playing out to the other side. Returns the agent that has just been given the
    /// floor and everything it was holding, in order, to deliver now.
    pub fn tick(&mut self, now_ms: u64, playing: [bool; 2]) -> Option<(Agent, Vec<Held>)> {
        for agent in [Agent::Interviewer, Agent::Answerer] {
            if playing[agent.index()] {
                self.last_sound_ms[agent.index()] = now_ms;
            }
        }
        let Some(holder) = self.holder else {
            // A free floor with something waiting: it goes at once.
            let next = [Agent::Interviewer, Agent::Answerer]
                .into_iter()
                .find(|agent| !self.held[agent.index()].is_empty())?;
            self.holder = Some(next);
            self.last_sound_ms[next.index()] = now_ms;
            return Some((next, self.release(next)));
        };
        let quiet = now_ms.saturating_sub(self.last_sound_ms[holder.index()]);
        // A turn ends after a short quiet when the words end a sentence, and
        // after a long one whatever they say, so a missing full stop can
        // never stall the conversation.
        let needed = if self.finished[holder.index()] {
            self.quiet_ms
        } else {
            self.quiet_ms * UNFINISHED_FACTOR
        };
        if playing[holder.index()] || quiet < needed {
            return None;
        }
        // The speaker has finished. Whoever was waiting goes next.
        self.holder = None;
        let next = holder.other();
        if self.held[next.index()].is_empty() {
            return None;
        }
        // A "mm-hm" or "let me think" held while the other spoke is not a
        // turn: playing it now would only interrupt the silence before the
        // real reply.
        if self.held_is_filler(next) {
            self.held[next.index()].clear();
            return None;
        }
        self.holder = Some(next);
        self.last_sound_ms[next.index()] = now_ms;
        Some((next, self.release(next)))
    }

    /// Whether everything `agent` holds is a backchannel or hesitation. Audio
    /// with no transcript yet is not judged: it may be the start of a reply.
    fn held_is_filler(&self, agent: Agent) -> bool {
        let text: String = self.held[agent.index()]
            .iter()
            .filter_map(|item| match item {
                Held::Transcript(delta) => Some(delta.as_str()),
                Held::Audio(_) => None,
            })
            .collect();
        crate::live::prethink::is_filler(&text)
    }

    /// Drop whatever `agent` is holding: it is not going to be heard.
    pub fn discard(&mut self, agent: Agent) {
        self.held[agent.index()].clear();
        self.held_pause_ms[agent.index()] = 0;
        self.held_tail_silent[agent.index()] = 0;
    }

    /// Everything `agent` was holding, in order; its words count as shown.
    fn release(&mut self, agent: Agent) -> Vec<Held> {
        let index = agent.index();
        // Silence at the end of what was held is not worth waiting through.
        let mut tail = std::mem::take(&mut self.held_tail_silent[index]);
        self.held_pause_ms[index] = 0;
        let mut items: Vec<Held> = self.held[index].drain(..).collect();
        while tail > 0 {
            match items
                .iter()
                .rposition(|item| matches!(item, Held::Audio(_)))
            {
                Some(at) => {
                    items.remove(at);
                    tail -= 1;
                }
                None => break,
            }
        }
        for item in &items {
            if let Held::Transcript(delta) = item {
                self.note_words(agent, delta);
            }
        }
        items
    }

    fn note_words(&mut self, agent: Agent, delta: &str) {
        let text = delta.trim_end();
        if !text.is_empty() {
            self.finished[agent.index()] = text.ends_with(['.', '?', '!']);
        }
    }

    /// The other agent holds the floor but has not been heard for a long time:
    /// waiting on it would stall the conversation.
    fn stale(&self, agent: Agent, now_ms: u64) -> bool {
        self.holder.is_some_and(|holder| {
            holder != agent
                && now_ms.saturating_sub(self.last_sound_ms[holder.index()]) >= self.quiet_ms * 4
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const I: Agent = Agent::Interviewer;
    const A: Agent = Agent::Answerer;

    #[test]
    fn a_quiet_interviewer_still_opens_and_hands_over_by_its_words() {
        // Agent 01's audio never crosses the voiced level: only its words say
        // it is talking. The floor must still open and pass.
        let mut floor = Floor::new(1_000);
        assert!(floor.audio(I, vec![1], false, 0).is_some());
        assert_eq!(floor.holder(), None, "quiet audio alone takes nothing");
        assert_eq!(
            floor.transcript(I, "Are you an AI?".into()).as_deref(),
            Some("Are you an AI?")
        );
        floor.words(I, 100);
        assert_eq!(floor.holder(), Some(I), "its words gave it the floor");

        // Agent 02 is no longer dropped as "before the interviewer spoke".
        assert!(
            floor.audio(A, vec![2], true, 600).is_none(),
            "held while 01 speaks"
        );
        // While the words still take time to say, the floor stays.
        assert_eq!(floor.tick(1_500, [true, false]), None);
        // Said and quiet: Agent 02 goes, with what it held.
        let (next, held) = floor.tick(2_600, [false, false]).expect("handed over");
        assert_eq!(next, A);
        assert_eq!(held, vec![Held::Audio(vec![2])]);
    }

    #[test]
    fn words_do_not_take_the_floor_from_the_speaker() {
        let mut floor = Floor::new(1_000);
        assert!(floor.audio(I, vec![1], true, 0).is_some());
        floor.words(A, 100);
        assert_eq!(floor.holder(), Some(I));
    }

    #[test]
    fn the_answer_waits_until_the_question_has_played_out() {
        let mut floor = Floor::new(700);
        assert!(
            floor.audio(I, vec![1], true, 0).is_some(),
            "the interviewer starts"
        );
        // Agent 02 jumps in during the question.
        assert!(
            floor.audio(A, vec![2], true, 1_000).is_none(),
            "held, not heard"
        );
        assert!(floor.transcript(A, "I led".into()).is_none());
        // The question is still playing out.
        assert_eq!(floor.tick(1_500, [true, false]), None);
        // Played out, but not yet quiet for long enough.
        assert_eq!(floor.tick(2_000, [false, false]), None);
        // Quiet: the answer goes, in the order it was produced.
        let (agent, held) = floor.tick(2_800, [false, false]).expect("released");
        assert_eq!(agent, A);
        assert_eq!(
            held,
            vec![Held::Audio(vec![2]), Held::Transcript("I led".into())]
        );
        assert_eq!(floor.holder(), Some(A));
    }

    #[test]
    fn the_interviewer_does_not_talk_over_the_answer_either() {
        let mut floor = Floor::new(700);
        floor.opened = true;
        floor.audio(A, vec![1], true, 0);
        assert!(floor.audio(I, vec![2], true, 300).is_none());
        assert_eq!(floor.tick(600, [false, false]), None);
        let (agent, _) = floor.tick(1_400, [false, false]).expect("released");
        assert_eq!(agent, I);
    }

    #[test]
    fn a_free_floor_lets_either_agent_start() {
        let mut floor = Floor::new(700);
        floor.opened = true;
        assert!(floor.audio(A, vec![1], true, 0).is_some());
        assert_eq!(floor.tick(2_000, [false, false]), None, "nothing waiting");
        assert_eq!(floor.holder(), None);
        assert!(floor.audio(I, vec![2], true, 2_100).is_some());
    }

    #[test]
    fn the_holder_keeps_talking_across_its_own_pauses() {
        let mut floor = Floor::new(700);
        floor.audio(I, vec![1], true, 0);
        assert!(floor.audio(I, vec![2], true, 500).is_some());
        assert_eq!(
            floor.tick(900, [false, false]),
            None,
            "a breath, not the end"
        );
    }

    #[test]
    fn a_stale_floor_does_not_stall_the_conversation() {
        let mut floor = Floor::new(700);
        floor.audio(I, vec![1], true, 0);
        // No ticks arrived (the loop was busy); much later Agent 02 speaks.
        assert!(floor.audio(A, vec![2], true, 5_000).is_some());
    }

    /// 40 ms of 24 kHz PCM16 at one amplitude: 0 is digital silence.
    fn pcm(amplitude: i16) -> Vec<u8> {
        std::iter::repeat_n(amplitude.to_le_bytes(), 960)
            .flatten()
            .collect()
    }

    #[test]
    fn a_minute_of_held_silence_is_not_replayed() {
        // Live training: Agent 01's "mm-hm" was held during Agent 02's long
        // answer, then a minute of its silence after it; all of it played
        // before its next question (held=783).
        let mut floor = Floor::new(700);
        assert!(floor.audio(I, pcm(6_000), true, 0).is_some());
        assert!(floor.tick(2_000, [false, false]).is_none());
        assert!(floor.audio(A, pcm(6_000), true, 2_000).is_some());
        assert!(
            floor.audio(I, pcm(6_000), true, 2_100).is_none(),
            "held: Agent 02 has the floor"
        );
        for n in 0..1_500u64 {
            floor.audio(I, pcm(0), false, 2_140 + n * 40);
            floor.audio(A, pcm(6_000), true, 2_140 + n * 40);
        }
        let (agent, held) = floor
            .tick(70_000, [false, false])
            .expect("the floor passes");
        assert_eq!(agent, I);
        let audio = held
            .iter()
            .filter(|item| matches!(item, Held::Audio(_)))
            .count();
        assert_eq!(
            audio, 1,
            "the speech only; pauses beyond 700 ms and trailing silence dropped"
        );
    }

    #[test]
    fn speech_is_voiced_and_streamed_pauses_are_not() {
        assert!(voiced(&pcm(6_000)), "about -15 dBFS: speech");
        assert!(!voiced(&pcm(0)), "digital silence");
        assert!(
            !voiced(&pcm(40)),
            "about -58 dBFS: a quiet stream, not a voice"
        );
    }

    #[test]
    fn silence_streamed_after_a_question_does_not_keep_the_floor() {
        let mut floor = Floor::new(700);
        assert!(floor.audio(I, pcm(6_000), true, 0).is_some());
        // GPT-Live keeps streaming after the question: silence, still delivered.
        for t in (40..3_000).step_by(40) {
            assert!(floor.audio(I, pcm(0), false, t).is_some());
        }
        // Agent 02 answers while that silence is still arriving.
        assert!(
            floor.audio(A, pcm(6_000), true, 500).is_none(),
            "held until the question has played out"
        );
        let (agent, held) = floor
            .tick(800, [false, false])
            .expect("the answer is released 700 ms after the last word");
        assert_eq!(agent, A);
        assert_eq!(held.len(), 1);
    }

    #[test]
    fn silence_from_the_waiting_agent_is_dropped_not_queued() {
        let mut floor = Floor::new(700);
        floor.audio(I, pcm(6_000), true, 0);
        assert!(floor.audio(A, pcm(0), false, 100).is_none());
        assert_eq!(floor.tick(800, [false, false]), None, "nothing was waiting");
        assert_eq!(floor.holder(), None);
    }

    #[test]
    fn the_next_question_is_not_blocked_by_the_answers_streamed_silence() {
        let mut floor = Floor::new(700);
        floor.opened = true;
        floor.audio(A, pcm(6_000), true, 0);
        for t in (40..2_000).step_by(40) {
            floor.audio(A, pcm(0), false, t);
        }
        assert_eq!(floor.tick(800, [false, false]), None);
        assert!(
            floor.audio(I, pcm(6_000), true, 900).is_some(),
            "Agent 01 asks the next question"
        );
        assert_eq!(floor.holder(), Some(I));
    }

    #[test]
    fn silence_on_a_free_floor_takes_nothing() {
        let mut floor = Floor::new(700);
        floor.opened = true;
        assert!(floor.audio(I, pcm(0), false, 0).is_some());
        assert_eq!(floor.holder(), None);
        assert!(floor.audio(A, pcm(6_000), true, 40).is_some());
        assert_eq!(floor.holder(), Some(A));
    }

    #[test]
    fn agent_01_opens_and_agent_02_cannot_speak_first() {
        let mut floor = Floor::new(700);
        assert!(
            floor.audio(A, pcm(6_000), true, 0).is_none(),
            "a greeting before the interviewer is dropped"
        );
        assert!(floor
            .transcript(A, "Hi, thanks for having me".into())
            .is_none());
        assert_eq!(
            floor.tick(800, [false, false]),
            None,
            "and nothing of it is queued"
        );
        assert!(
            floor.audio(I, pcm(6_000), true, 1_000).is_some(),
            "the interviewer opens"
        );
        assert!(
            floor.audio(A, pcm(6_000), true, 1_200).is_none(),
            "now held for its turn, not dropped"
        );
        let (agent, _) = floor
            .tick(2_000, [false, false])
            .expect("released after the question");
        assert_eq!(agent, A);
    }

    #[test]
    fn a_pause_inside_a_sentence_does_not_end_the_turn() {
        let mut floor = Floor::new(700);
        floor.audio(I, pcm(6_000), true, 0);
        floor.transcript(I, "Tell me about a project you are proud".into());
        assert!(floor.audio(A, pcm(6_000), true, 300).is_none());
        // 900 ms of quiet, but the sentence is not finished: Agent 02 keeps waiting.
        assert_eq!(floor.tick(900, [false, false]), None);
        floor.audio(I, pcm(6_000), true, 1_000);
        floor.transcript(I, " of, and what your part in it was?".into());
        let (agent, _) = floor
            .tick(1_800, [false, false])
            .expect("the question is finished");
        assert_eq!(agent, A);
    }

    #[test]
    fn an_unfinished_sentence_still_ends_the_turn_after_a_long_quiet() {
        let mut floor = Floor::new(700);
        floor.audio(I, pcm(6_000), true, 0);
        floor.transcript(I, "So tell me".into());
        floor.audio(A, pcm(6_000), true, 300);
        floor.transcript(A, "I would split the service.".into());
        assert_eq!(floor.tick(1_300, [false, false]), None);
        assert!(
            floor.tick(1_400, [false, false]).is_some(),
            "twice the quiet, whatever the words"
        );
    }

    #[test]
    fn the_default_waits_a_full_second_after_the_question() {
        let mut floor = Floor::default();
        floor.audio(I, pcm(6_000), true, 0);
        floor.transcript(I, "How would you shard it?".into());
        floor.audio(A, pcm(6_000), true, 100);
        floor.transcript(A, "By tenant.".into());
        assert_eq!(
            floor.tick(900, [false, false]),
            None,
            "Agent 01 may still go on"
        );
        assert_eq!(
            floor.tick(1_000, [false, false]).map(|(agent, _)| agent),
            Some(A)
        );
    }

    #[test]
    fn a_held_backchannel_is_dropped_not_played_after_the_speaker() {
        let mut floor = Floor::new(700);
        floor.audio(I, pcm(6_000), true, 0);
        floor.transcript(I, "Tell me about the outage.".into());
        assert!(floor.audio(A, pcm(6_000), true, 200).is_none());
        assert!(floor.transcript(A, "Mm-hm.".into()).is_none());
        assert_eq!(
            floor.tick(800, [false, false]),
            None,
            "nothing worth the floor"
        );
        assert_eq!(floor.holder(), None);
        assert!(
            floor.audio(I, pcm(6_000), true, 900).is_some(),
            "the floor is free again"
        );
    }

    #[test]
    fn discarding_drops_what_an_agent_held() {
        let mut floor = Floor::new(700);
        floor.audio(I, pcm(6_000), true, 0);
        floor.audio(A, pcm(6_000), true, 100);
        floor.discard(A);
        assert_eq!(floor.tick(800, [false, false]), None);
    }
}
