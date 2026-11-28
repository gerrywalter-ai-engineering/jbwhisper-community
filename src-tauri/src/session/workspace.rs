//! The interview as the workspace sees it: turns, and everything made for them.
//!
//! One interviewer question and everything produced for it is a [`Turn`]. This
//! module is the vocabulary and the fold: [`WorkspaceEvent`] is what gets
//! written to the session log, and [`InterviewState::apply`] turns a sequence
//! of them into the state both overlays draw.
//!
//! The fold is pure and total. That is the whole design: the state on screen,
//! the state after a crash and the state of a closed session opened a week
//! later are the same function of the same lines, so they cannot disagree.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// What an answer stands on. Exactly two, and never decided by the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    /// Built only from vault excerpts that are stored with the turn.
    Grounded,
    /// The model's own knowledge, produced in the moment.
    #[default]
    Live,
}

/// Who wrote an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Author {
    /// The classic pipeline: transcript → retrieval → streamed text.
    #[default]
    Classic,
    /// The GPT-Live answerer in the training duplex.
    Agent02,
    /// The interview's own GPT-Live session.
    GptLive,
}

/// Who answers from the next turn on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Answerer {
    #[default]
    Classic,
    Agent02,
}

/// What sort of question a turn is. Shapes the answer; never gates grounding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TurnKind {
    Experience,
    Knowledge,
    Architecture,
    Coding,
    Screen,
    Behavioural,
    #[default]
    Other,
}

impl TurnKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Experience => "experience",
            Self::Knowledge => "knowledge",
            Self::Architecture => "architecture",
            Self::Coding => "coding",
            Self::Screen => "screen",
            Self::Behavioural => "behavioural",
            Self::Other => "other",
        }
    }
}

/// How a turn came to exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TurnOrigin {
    #[default]
    Spoken,
    Typed,
    Screenshot,
    FollowUp,
}

/// Which half of a two-part answer a fragment belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    /// The short answer built from the notes.
    Grounded,
    /// Everything the model adds from its own knowledge.
    #[default]
    Live,
}

/// Where an answer version ended up. Nothing is dropped for having ended badly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AnswerState {
    #[default]
    Streaming,
    Done,
    Error,
    Cancelled,
    Superseded,
    Discarded,
}

/// How well the notes matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Strength {
    Strong,
    #[default]
    Partial,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Retriever {
    Lexical,
    Semantic,
    #[default]
    Fused,
}

/// One piece of a note, exactly as it was handed to the model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Excerpt {
    /// The chunk id. Stable for one state of the index.
    pub id: String,
    pub path: String,
    #[serde(default)]
    pub heading: Vec<String>,
    pub text: String,
    #[serde(default)]
    pub score: f64,
    #[serde(default)]
    pub retriever: Retriever,
}

/// Longest excerpt shown or stored, in characters.
pub const EXCERPT_CHARS: usize = 600;
/// Most excerpts shown for one answer.
pub const EXCERPTS_SHOWN: usize = 3;

impl Excerpt {
    /// Capped for the wire and the log. The cap is on characters, not bytes.
    #[must_use]
    pub fn trimmed(mut self) -> Self {
        if self.text.chars().count() > EXCERPT_CHARS {
            self.text = self.text.chars().take(EXCERPT_CHARS).collect();
        }
        self
    }
}

/// The three-state Diagrams switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DiagramSwitch {
    Off,
    #[default]
    Auto,
    Always,
}

/// What a turn gets in the way of a diagram.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagramPolicy {
    /// None is drawn.
    Skip,
    /// The diagram model may decline, as it always could.
    Optional,
    /// One is drawn whatever the answer's length, retried once on a bad parse.
    Required,
}

/// The four switches that change behaviour mid-interview.
///
/// Read once per turn, as a copy: a toggle never changes an answer that is
/// already being written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LiveSwitches {
    pub notes_first: bool,
    pub diagrams: DiagramSwitch,
    pub coding_tests: bool,
    pub screens_join: bool,
}

impl Default for LiveSwitches {
    fn default() -> Self {
        Self {
            notes_first: true,
            diagrams: DiagramSwitch::Auto,
            coding_tests: true,
            screens_join: true,
        }
    }
}

impl LiveSwitches {
    /// Set one switch by its wire name. `None` when the name or value is not one.
    pub fn with(mut self, name: &str, value: &str) -> Option<Self> {
        let flag = |value: &str| match value {
            "on" | "true" => Some(true),
            "off" | "false" => Some(false),
            _ => None,
        };
        match name {
            "notesFirst" | "notes_first" => self.notes_first = flag(value)?,
            "codingTests" | "coding_tests" => self.coding_tests = flag(value)?,
            "screensJoin" | "screens_join" => self.screens_join = flag(value)?,
            "diagrams" => {
                self.diagrams = match value {
                    "off" => DiagramSwitch::Off,
                    "auto" => DiagramSwitch::Auto,
                    "always" => DiagramSwitch::Always,
                    _ => return None,
                }
            }
            _ => return None,
        }
        Some(self)
    }

    /// Whether an answer with notes on record is written notes-first: the
    /// short grounded part, then the live part. Off, the notes still reach
    /// the prompt and the record, but the answer is one part and live.
    pub const fn two_part(&self, has_notes: bool) -> bool {
        has_notes && self.notes_first
    }

    /// What the Diagrams switch asks for a turn of this kind.
    pub const fn diagram_policy(&self, kind: TurnKind) -> DiagramPolicy {
        match (self.diagrams, kind) {
            (DiagramSwitch::Off, _) => DiagramPolicy::Skip,
            (DiagramSwitch::Always, _) | (DiagramSwitch::Auto, TurnKind::Architecture) => {
                DiagramPolicy::Required
            }
            (DiagramSwitch::Auto, _) => DiagramPolicy::Optional,
        }
    }

    /// Whether a coding answer uses the staff-engineer sections with tests.
    pub const fn staff_coding(&self, kind: TurnKind) -> bool {
        self.coding_tests && matches!(kind, TurnKind::Coding)
    }

    /// Whether a screenshot with no question of its own joins the active turn.
    pub const fn screen_joins(&self, turn_age_ms: u64, active_turn_ms: u64) -> bool {
        self.screens_join && turn_age_ms < active_turn_ms
    }

    /// The value of one switch as a word, for the log.
    pub fn word(&self, name: &str) -> &'static str {
        let flag = |on: bool| if on { "on" } else { "off" };
        match name {
            "notesFirst" | "notes_first" => flag(self.notes_first),
            "codingTests" | "coding_tests" => flag(self.coding_tests),
            "screensJoin" | "screens_join" => flag(self.screens_join),
            "diagrams" => match self.diagrams {
                DiagramSwitch::Off => "off",
                DiagramSwitch::Auto => "auto",
                DiagramSwitch::Always => "always",
            },
            _ => "",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CodeArtifact {
    pub id: String,
    pub language: String,
    #[serde(default)]
    pub title: String,
    pub code: String,
    #[serde(default)]
    pub notes: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub id: String,
    #[serde(default)]
    pub score: f64,
}

/// One thing that happened in the workspace, as written to the session log.
///
/// Additive only. A reader that does not know a variant skips the line, so an
/// older build can still open a newer interview.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkspaceEvent {
    TurnOpened {
        turn_id: u64,
        question: String,
        #[serde(default)]
        kind: TurnKind,
        #[serde(default)]
        origin: TurnOrigin,
        #[serde(default)]
        segment_ids: Vec<u64>,
    },
    /// An answer version placed in a turn while its question was still only a
    /// preamble ("Assume we check expiry on put.") moves to the turn its real
    /// question opened.
    AnswerMoved {
        version: u64,
        from: u64,
        to: u64,
    },
    /// The question of a turn, read again: a full-duplex answer starts while
    /// the question is still being asked, and its wording settles afterwards.
    TurnRevised {
        turn_id: u64,
        question: String,
        #[serde(default)]
        kind: TurnKind,
    },
    VaultSearch {
        turn_id: u64,
        /// The question as heard.
        raw: String,
        /// What was actually searched.
        query: String,
        mode: String,
        elapsed_ms: u64,
        hit: bool,
        #[serde(default)]
        hits: Vec<SearchHit>,
        #[serde(default)]
        index_revision: String,
        #[serde(default)]
        from_cache: bool,
    },
    Evidence {
        turn_id: u64,
        version: u64,
        #[serde(default)]
        strength: Strength,
        /// Excerpts not yet in the log, in full. Each is stored once.
        #[serde(default)]
        excerpts: Vec<Excerpt>,
        /// Every excerpt this answer was given, in order, by id.
        ids: Vec<String>,
        #[serde(default)]
        index_revision: String,
    },
    AnswerStarted {
        turn_id: u64,
        version: u64,
        /// `original` or `grounded`: the answer engine's own variants.
        #[serde(default)]
        variant: String,
        #[serde(default)]
        mode: String,
        #[serde(default)]
        provider: String,
        #[serde(default)]
        model: String,
        #[serde(default)]
        basis: Basis,
        #[serde(default)]
        author: Author,
        #[serde(default)]
        from_cache: bool,
    },
    /// What a streaming answer had written so far. A checkpoint, so a crash
    /// mid-answer keeps most of it.
    AnswerProgress {
        version: u64,
        #[serde(default)]
        variant: String,
        text: String,
        #[serde(default)]
        live_text: String,
    },
    AnswerFinished {
        version: u64,
        #[serde(default)]
        variant: String,
        state: AnswerState,
        #[serde(default)]
        text: String,
        #[serde(default)]
        live_text: String,
        #[serde(default)]
        message: Option<String>,
        #[serde(default)]
        first_token_ms: u64,
        #[serde(default)]
        total_ms: u64,
    },
    BasisChanged {
        turn_id: u64,
        version: u64,
        part: Part,
        basis: Basis,
        reason: String,
        /// The sentence a supervisor finding was about, when there was one.
        #[serde(default)]
        sentence: Option<String>,
    },
    Diagram {
        turn_id: u64,
        version: u64,
        kind: String,
        grammar: String,
        mermaid: String,
        /// The walk through the diagram shown under it.
        #[serde(default)]
        steps: Vec<String>,
        #[serde(default)]
        required: bool,
    },
    /// A required diagram that could not be drawn, and how often it was tried.
    DiagramFailed {
        turn_id: u64,
        version: u64,
        reason: String,
        #[serde(default)]
        retries: u32,
    },
    Code {
        turn_id: u64,
        version: u64,
        artifacts: Vec<CodeArtifact>,
    },
    Attachment {
        turn_id: u64,
        id: String,
        /// `screen` or `file`.
        kind: String,
        /// A capped data URL. The full image is never written.
        #[serde(default)]
        thumbnail: String,
        #[serde(default)]
        summary: String,
        #[serde(default)]
        is_new_task: bool,
    },
    SwitchChanged {
        name: String,
        from: String,
        to: String,
        switches: LiveSwitches,
    },
    AnswererChanged {
        answerer: Answerer,
    },
}

/// One answer version inside a turn. Every version is kept.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TurnAnswer {
    pub version: u64,
    pub mode: String,
    pub provider: String,
    pub model: String,
    pub basis: Basis,
    pub author: Author,
    pub from_cache: bool,
    pub state: AnswerState,
    /// The primary text: the grounded part when the basis is grounded.
    pub text: String,
    /// The model's own part beneath a grounded answer. Empty when there is none.
    pub live_text: String,
    pub message: Option<String>,
    pub first_token_ms: u64,
    pub total_ms: u64,
    /// The engine's grounded-review variant of the same version, when it ran.
    pub review_text: String,
    pub review_state: Option<AnswerState>,
    /// Excerpt ids this version was given.
    pub evidence: Vec<String>,
    pub strength: Option<Strength>,
    pub diagram: Option<TurnDiagram>,
    pub code: Vec<CodeArtifact>,
    pub basis_changes: Vec<BasisChange>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TurnDiagram {
    pub kind: String,
    pub grammar: String,
    pub mermaid: String,
    /// The walk through the diagram, step by step, shown under it.
    #[serde(default)]
    pub steps: Vec<String>,
    pub required: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BasisChange {
    pub part: Part,
    pub basis: Basis,
    pub reason: String,
    pub sentence: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TurnSearch {
    pub raw: String,
    pub query: String,
    pub mode: String,
    pub elapsed_ms: u64,
    pub hit: bool,
    pub hits: Vec<SearchHit>,
    pub index_revision: String,
    pub from_cache: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TurnAttachment {
    pub id: String,
    pub kind: String,
    pub thumbnail: String,
    pub summary: String,
    pub is_new_task: bool,
}

/// One interviewer question and everything produced for it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Turn {
    pub turn_id: u64,
    pub question: String,
    pub kind: TurnKind,
    pub origin: TurnOrigin,
    pub segment_ids: Vec<u64>,
    /// Session clock, milliseconds.
    pub opened_at_ms: u64,
    pub searches: Vec<TurnSearch>,
    pub answers: Vec<TurnAnswer>,
    pub attachments: Vec<TurnAttachment>,
}

impl Turn {
    pub fn answer(&self, version: u64) -> Option<&TurnAnswer> {
        self.answers.iter().find(|answer| answer.version == version)
    }

    fn answer_mut(&mut self, version: u64) -> Option<&mut TurnAnswer> {
        self.answers
            .iter_mut()
            .find(|answer| answer.version == version)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwitchChange {
    pub at_ms: u64,
    pub name: String,
    pub from: String,
    pub to: String,
}

/// The whole interview, as a projection of its log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct InterviewState {
    pub turns: Vec<Turn>,
    /// Every excerpt shown in this interview, once, by id.
    pub excerpts: BTreeMap<String, Excerpt>,
    pub switches: LiveSwitches,
    pub answerer: Answerer,
    pub switch_changes: Vec<SwitchChange>,
    /// Which turn each answer version belongs to.
    #[serde(skip)]
    pub versions: BTreeMap<u64, u64>,
}

impl InterviewState {
    pub fn turn(&self, turn_id: u64) -> Option<&Turn> {
        self.turns.iter().find(|turn| turn.turn_id == turn_id)
    }

    fn turn_mut(&mut self, turn_id: u64) -> Option<&mut Turn> {
        self.turns.iter_mut().find(|turn| turn.turn_id == turn_id)
    }

    pub fn turn_of(&self, version: u64) -> Option<u64> {
        self.versions.get(&version).copied()
    }

    fn answer_mut(&mut self, version: u64) -> Option<&mut TurnAnswer> {
        let turn_id = self.turn_of(version)?;
        self.turn_mut(turn_id)?.answer_mut(version)
    }

    /// The highest turn id in use, so the next one never collides.
    pub fn last_turn_id(&self) -> u64 {
        self.turns
            .iter()
            .map(|turn| turn.turn_id)
            .max()
            .unwrap_or(0)
    }

    /// Fold one event in. Unknown references are ignored rather than invented:
    /// a log with a missing line still yields everything the other lines say.
    pub fn apply(&mut self, at_ms: u64, event: &WorkspaceEvent) {
        match event {
            WorkspaceEvent::TurnOpened {
                turn_id,
                question,
                kind,
                origin,
                segment_ids,
            } => {
                if self.turn(*turn_id).is_none() {
                    self.turns.push(Turn {
                        turn_id: *turn_id,
                        question: question.clone(),
                        kind: *kind,
                        origin: *origin,
                        segment_ids: segment_ids.clone(),
                        opened_at_ms: at_ms,
                        ..Turn::default()
                    });
                }
            }
            WorkspaceEvent::AnswerMoved { version, from, to } => {
                let moved = self.turn_mut(*from).and_then(|turn| {
                    let index = turn
                        .answers
                        .iter()
                        .position(|answer| answer.version == *version)?;
                    Some(turn.answers.remove(index))
                });
                self.versions.insert(*version, *to);
                if let (Some(answer), Some(turn)) = (moved, self.turn_mut(*to)) {
                    turn.answers.push(answer);
                }
            }
            WorkspaceEvent::TurnRevised {
                turn_id,
                question,
                kind,
            } => {
                if let Some(turn) = self.turn_mut(*turn_id) {
                    turn.question.clone_from(question);
                    turn.kind = *kind;
                }
            }
            WorkspaceEvent::VaultSearch {
                turn_id,
                raw,
                query,
                mode,
                elapsed_ms,
                hit,
                hits,
                index_revision,
                from_cache,
            } => {
                if let Some(turn) = self.turn_mut(*turn_id) {
                    turn.searches.push(TurnSearch {
                        raw: raw.clone(),
                        query: query.clone(),
                        mode: mode.clone(),
                        elapsed_ms: *elapsed_ms,
                        hit: *hit,
                        hits: hits.clone(),
                        index_revision: index_revision.clone(),
                        from_cache: *from_cache,
                    });
                }
            }
            WorkspaceEvent::Evidence {
                turn_id,
                version,
                strength,
                excerpts,
                ids,
                ..
            } => {
                for excerpt in excerpts {
                    self.excerpts
                        .entry(excerpt.id.clone())
                        .or_insert_with(|| excerpt.clone());
                }
                self.versions.entry(*version).or_insert(*turn_id);
                if let Some(turn) = self.turn_mut(*turn_id) {
                    // Evidence can arrive before the answer announces itself;
                    // the slot is made here and filled in when it does.
                    if turn.answer(*version).is_none() {
                        turn.answers.push(TurnAnswer {
                            version: *version,
                            ..TurnAnswer::default()
                        });
                    }
                    if let Some(answer) = turn.answer_mut(*version) {
                        answer.evidence.clone_from(ids);
                        answer.strength = Some(*strength);
                    }
                }
            }
            WorkspaceEvent::AnswerStarted {
                turn_id,
                version,
                variant,
                mode,
                provider,
                model,
                basis,
                author,
                from_cache,
            } => {
                self.versions.insert(*version, *turn_id);
                let Some(turn) = self.turn_mut(*turn_id) else {
                    return;
                };
                if variant == "grounded" {
                    if let Some(answer) = turn.answer_mut(*version) {
                        answer.review_text.clear();
                        answer.review_state = Some(AnswerState::Streaming);
                    }
                    return;
                }
                if turn.answer(*version).is_none() {
                    turn.answers.push(TurnAnswer {
                        version: *version,
                        ..TurnAnswer::default()
                    });
                }
                if let Some(answer) = turn.answer_mut(*version) {
                    answer.mode.clone_from(mode);
                    answer.provider.clone_from(provider);
                    answer.model.clone_from(model);
                    answer.basis = *basis;
                    answer.author = *author;
                    answer.from_cache = *from_cache;
                    answer.state = AnswerState::Streaming;
                    answer.text.clear();
                    answer.live_text.clear();
                    answer.message = None;
                }
            }
            WorkspaceEvent::AnswerProgress {
                version,
                variant,
                text,
                live_text,
            } => {
                if let Some(answer) = self.answer_mut(*version) {
                    if variant == "grounded" {
                        answer.review_text.clone_from(text);
                    } else {
                        answer.text.clone_from(text);
                        answer.live_text.clone_from(live_text);
                    }
                }
            }
            WorkspaceEvent::AnswerFinished {
                version,
                variant,
                state,
                text,
                live_text,
                message,
                first_token_ms,
                total_ms,
            } => {
                if let Some(answer) = self.answer_mut(*version) {
                    if variant == "grounded" {
                        if !text.is_empty() {
                            answer.review_text.clone_from(text);
                        }
                        answer.review_state = Some(*state);
                        return;
                    }
                    // A failure keeps what had streamed: the text is part of
                    // what was written in this interview, however it ended.
                    if !text.is_empty() || *state == AnswerState::Done {
                        answer.text.clone_from(text);
                        answer.live_text.clone_from(live_text);
                    }
                    answer.state = *state;
                    answer.message.clone_from(message);
                    answer.first_token_ms = *first_token_ms;
                    answer.total_ms = *total_ms;
                }
            }
            WorkspaceEvent::BasisChanged {
                version,
                part,
                basis,
                reason,
                sentence,
                ..
            } => {
                if let Some(answer) = self.answer_mut(*version) {
                    if *part == Part::Grounded || answer.live_text.is_empty() {
                        answer.basis = *basis;
                    }
                    answer.basis_changes.push(BasisChange {
                        part: *part,
                        basis: *basis,
                        reason: reason.clone(),
                        sentence: sentence.clone(),
                    });
                }
            }
            WorkspaceEvent::Diagram {
                version,
                kind,
                grammar,
                mermaid,
                steps,
                required,
                ..
            } => {
                if let Some(answer) = self.answer_mut(*version) {
                    answer.diagram = Some(TurnDiagram {
                        kind: kind.clone(),
                        grammar: grammar.clone(),
                        mermaid: mermaid.clone(),
                        steps: steps.clone(),
                        required: *required,
                    });
                }
            }
            WorkspaceEvent::DiagramFailed { .. } => {}
            WorkspaceEvent::Code {
                version, artifacts, ..
            } => {
                if let Some(answer) = self.answer_mut(*version) {
                    answer.code.clone_from(artifacts);
                }
            }
            WorkspaceEvent::Attachment {
                turn_id,
                id,
                kind,
                thumbnail,
                summary,
                is_new_task,
            } => {
                if let Some(turn) = self.turn_mut(*turn_id) {
                    if !turn.attachments.iter().any(|known| known.id == *id) {
                        turn.attachments.push(TurnAttachment {
                            id: id.clone(),
                            kind: kind.clone(),
                            thumbnail: thumbnail.clone(),
                            summary: summary.clone(),
                            is_new_task: *is_new_task,
                        });
                    }
                }
            }
            WorkspaceEvent::SwitchChanged {
                name,
                from,
                to,
                switches,
            } => {
                self.switches = *switches;
                self.switch_changes.push(SwitchChange {
                    at_ms,
                    name: name.clone(),
                    from: from.clone(),
                    to: to.clone(),
                });
            }
            WorkspaceEvent::AnswererChanged { answerer } => {
                self.answerer = *answerer;
                self.switch_changes.push(SwitchChange {
                    at_ms,
                    name: "answerer".into(),
                    from: String::new(),
                    to: match answerer {
                        Answerer::Classic => "classic".into(),
                        Answerer::Agent02 => "agent02".into(),
                    },
                });
            }
        }
    }

    /// Rebuild from a log. Answers still streaming when the log ends were cut
    /// off by whatever ended it, and say so.
    pub fn replay<'a>(events: impl IntoIterator<Item = (u64, &'a WorkspaceEvent)>) -> Self {
        let mut state = Self::default();
        for (at_ms, event) in events {
            state.apply(at_ms, event);
        }
        state
    }

    /// Mark everything still streaming as cancelled. For a recovered log only.
    pub fn close_open_answers(&mut self) {
        for answer in self.turns.iter_mut().flat_map(|turn| &mut turn.answers) {
            if answer.state == AnswerState::Streaming {
                answer.state = AnswerState::Cancelled;
                answer.message = Some("The app stopped before this answer finished.".into());
            }
            if answer.review_state == Some(AnswerState::Streaming) {
                answer.review_state = Some(AnswerState::Cancelled);
            }
        }
    }
}

/// A question reduced to what makes two askings "the same question".
pub fn normalise_question(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opened(turn_id: u64, question: &str) -> WorkspaceEvent {
        WorkspaceEvent::TurnOpened {
            turn_id,
            question: question.into(),
            kind: TurnKind::Experience,
            origin: TurnOrigin::Spoken,
            segment_ids: vec![],
        }
    }

    fn started(turn_id: u64, version: u64, basis: Basis, author: Author) -> WorkspaceEvent {
        WorkspaceEvent::AnswerStarted {
            turn_id,
            version,
            variant: "original".into(),
            mode: "hybrid".into(),
            provider: "openai".into(),
            model: "m".into(),
            basis,
            author,
            from_cache: false,
        }
    }

    fn finished(version: u64, state: AnswerState, text: &str) -> WorkspaceEvent {
        WorkspaceEvent::AnswerFinished {
            version,
            variant: "original".into(),
            state,
            text: text.into(),
            live_text: String::new(),
            message: None,
            first_token_ms: 1,
            total_ms: 2,
        }
    }

    #[test]
    fn a_turn_keeps_every_version_including_the_ones_that_were_replaced() {
        let events = [
            opened(1, "How did you scale it?"),
            started(1, 10, Basis::Live, Author::Classic),
            finished(10, AnswerState::Superseded, "Half an ans"),
            started(1, 11, Basis::Grounded, Author::Classic),
            finished(11, AnswerState::Done, "We sharded by tenant."),
        ];
        let state = InterviewState::replay(events.iter().map(|event| (0, event)));

        let turn = state.turn(1).expect("turn");
        assert_eq!(turn.answers.len(), 2);
        assert_eq!(turn.answers[0].state, AnswerState::Superseded);
        assert_eq!(turn.answers[0].text, "Half an ans");
        assert_eq!(turn.answers[1].basis, Basis::Grounded);
        assert_eq!(state.turn_of(11), Some(1));
    }

    #[test]
    fn evidence_that_arrives_before_the_answer_is_kept_for_it() {
        let excerpt = Excerpt {
            id: "c1".into(),
            path: "Work/Ingestion.md".into(),
            heading: vec!["Scaling".into()],
            text: "Sharded by tenant in 2023.".into(),
            score: 0.8,
            retriever: Retriever::Fused,
        };
        let events = [
            opened(1, "How did you scale it?"),
            WorkspaceEvent::Evidence {
                turn_id: 1,
                version: 5,
                strength: Strength::Strong,
                excerpts: vec![excerpt.clone()],
                ids: vec!["c1".into()],
                index_revision: "v:1:1".into(),
            },
            started(1, 5, Basis::Grounded, Author::Agent02),
        ];
        let state = InterviewState::replay(events.iter().map(|event| (0, event)));

        let answer = state
            .turn(1)
            .and_then(|turn| turn.answer(5))
            .expect("answer");
        assert_eq!(answer.evidence, vec!["c1".to_owned()]);
        assert_eq!(answer.strength, Some(Strength::Strong));
        assert_eq!(answer.author, Author::Agent02);
        assert_eq!(state.excerpts.get("c1"), Some(&excerpt));
    }

    #[test]
    fn an_excerpt_is_stored_once_however_often_it_is_used() {
        let evidence = |turn_id, version, excerpts: Vec<Excerpt>| WorkspaceEvent::Evidence {
            turn_id,
            version,
            strength: Strength::Strong,
            excerpts,
            ids: vec!["c1".into()],
            index_revision: String::new(),
        };
        let excerpt = Excerpt {
            id: "c1".into(),
            text: "first".into(),
            ..Excerpt::default()
        };
        let events = [
            opened(1, "q"),
            evidence(1, 1, vec![excerpt]),
            opened(2, "q again"),
            evidence(2, 2, vec![]),
        ];
        let state = InterviewState::replay(events.iter().map(|event| (0, event)));

        assert_eq!(state.excerpts.len(), 1);
        assert_eq!(state.turn(2).unwrap().answers[0].evidence, vec!["c1"]);
    }

    #[test]
    fn a_failed_answer_keeps_the_text_it_had_streamed() {
        let events = [
            opened(1, "q"),
            started(1, 1, Basis::Live, Author::Classic),
            WorkspaceEvent::AnswerProgress {
                version: 1,
                variant: "original".into(),
                text: "Load shed fi".into(),
                live_text: String::new(),
            },
            WorkspaceEvent::AnswerFinished {
                version: 1,
                variant: "original".into(),
                state: AnswerState::Error,
                text: String::new(),
                live_text: String::new(),
                message: Some("stream broke".into()),
                first_token_ms: 0,
                total_ms: 0,
            },
        ];
        let state = InterviewState::replay(events.iter().map(|event| (0, event)));

        let answer = &state.turn(1).unwrap().answers[0];
        assert_eq!(answer.text, "Load shed fi");
        assert_eq!(answer.state, AnswerState::Error);
        assert_eq!(answer.message.as_deref(), Some("stream broke"));
    }

    #[test]
    fn a_recovered_log_says_which_answers_were_cut_off() {
        let events = [opened(1, "q"), started(1, 1, Basis::Live, Author::Classic)];
        let mut state = InterviewState::replay(events.iter().map(|event| (0, event)));
        state.close_open_answers();

        assert_eq!(
            state.turn(1).unwrap().answers[0].state,
            AnswerState::Cancelled
        );
    }

    #[test]
    fn switch_changes_are_kept_with_their_time() {
        let switches = LiveSwitches::default().with("notesFirst", "off").unwrap();
        let event = WorkspaceEvent::SwitchChanged {
            name: "notesFirst".into(),
            from: "on".into(),
            to: "off".into(),
            switches,
        };
        let state = InterviewState::replay([(41_000, &event)]);

        assert!(!state.switches.notes_first);
        assert_eq!(state.switch_changes[0].at_ms, 41_000);
    }

    #[test]
    fn each_switch_decides_exactly_its_own_behaviour() {
        let on = LiveSwitches::default();
        let off = LiveSwitches {
            notes_first: false,
            diagrams: DiagramSwitch::Off,
            coding_tests: false,
            screens_join: false,
        };

        // Notes first.
        assert!(on.two_part(true));
        assert!(!on.two_part(false), "no notes, nothing to put first");
        assert!(!off.two_part(true));

        // Diagrams: off / auto / always.
        assert_eq!(
            off.diagram_policy(TurnKind::Architecture),
            DiagramPolicy::Skip
        );
        assert_eq!(
            on.diagram_policy(TurnKind::Architecture),
            DiagramPolicy::Required
        );
        assert_eq!(
            on.diagram_policy(TurnKind::Experience),
            DiagramPolicy::Optional
        );
        let always = on.with("diagrams", "always").unwrap();
        assert_eq!(
            always.diagram_policy(TurnKind::Behavioural),
            DiagramPolicy::Required
        );

        // Coding + tests.
        assert!(on.staff_coding(TurnKind::Coding));
        assert!(!on.staff_coding(TurnKind::Knowledge));
        assert!(!off.staff_coding(TurnKind::Coding));

        // Screens join question.
        assert!(on.screen_joins(30_000, 120_000));
        assert!(
            !on.screen_joins(121_000, 120_000),
            "a stale turn is not joined"
        );
        assert!(!off.screen_joins(1_000, 120_000));
    }

    #[test]
    fn switches_reject_names_and_values_that_are_not_theirs() {
        let switches = LiveSwitches::default();
        assert!(switches.with("diagrams", "always").is_some());
        assert!(switches.with("diagrams", "on").is_none());
        assert!(switches.with("followNewest", "on").is_none());
        assert_eq!(switches.word("diagrams"), "auto");
    }

    #[test]
    fn events_round_trip_through_their_wire_form() {
        let event = started(3, 9, Basis::Grounded, Author::Agent02);
        let line = serde_json::to_string(&event).unwrap();
        assert!(line.contains(r#""type":"answer_started""#));
        assert_eq!(
            serde_json::from_str::<WorkspaceEvent>(&line).unwrap(),
            event
        );
    }

    #[test]
    fn the_same_question_normalises_the_same_way() {
        assert_eq!(
            normalise_question("  How did you scale it? "),
            normalise_question("how did you scale it")
        );
    }

    #[test]
    fn long_excerpts_are_capped_on_characters() {
        let excerpt = Excerpt {
            text: "ä".repeat(EXCERPT_CHARS + 50),
            ..Excerpt::default()
        }
        .trimmed();
        assert_eq!(excerpt.text.chars().count(), EXCERPT_CHARS);
    }
}
