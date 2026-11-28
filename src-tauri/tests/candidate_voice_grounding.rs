//! The one property that makes the Candidate Voice Profile safe.
//!
//! ```text
//! Candidate evidence tells the model what the candidate may truthfully claim.
//! Candidate voice tells the model how the candidate prefers to say it.
//! ```
//!
//! This file exists because that sentence is easy to agree with and easy to
//! break. A style example is a block of the candidate's own sentences, and
//! everything else the prompt contains is there precisely so the model will
//! believe it — so the default reading of a voice section is "more facts about
//! this person", and every mechanism that prevents it has to be checked.
//!
//! There are three, and they are independent on purpose:
//!
//! 1. **Redaction.** The employers, projects, people, figures, money and dates
//!    are removed before an example reaches a prompt, so there is nothing in
//!    the section to claim even if the heading is ignored.
//! 2. **Labelling.** The section says what it is and what it is not, so a model
//!    that reconstructs something anyway has been told not to use it.
//! 3. **Structure.** Voice is not an evidence source, does not satisfy the
//!    package's own test for personal evidence, and does not suppress the "no
//!    candidate evidence" warning — so the rest of the prompt behaves exactly
//!    as it would if the section were not there.
//!
//! Any one of these failing quietly is the failure the whole application exists
//! to prevent: a fluent, plausible, invented anecdote, read aloud by somebody
//! who cannot check it.

use sb_interviewer_lib::config::VoiceConfig;
use sb_interviewer_lib::context::{ContextBuilder, EvidenceSource};
use sb_interviewer_lib::retrieval::AnswerMode;
use sb_interviewer_lib::voice::{
    self, defactualize, AnswerVoice, VoiceCategory, VoiceSampleSource, VoiceStore,
};

/// The specification's own leakage scenario, in section 23.2.
///
/// A voice example naming a company and a metric, and no candidate evidence
/// whatsoever.
const LEAKY_ANSWER: &str = "At FooCorp we handled 50 million requests a day on the ingest tier, \
                            so in 2019 I split the hot path off before it took the reporting \
                            database down with it.";

const LEAKY_QUESTION: &str = "Have you operated high-scale systems at FooCorp?";

fn store_with_leaky_sample() -> (tempfile::TempDir, VoiceStore, VoiceConfig) {
    let temporary = tempfile::tempdir().expect("temp dir");
    let store = VoiceStore::open(temporary.path().join("voice"));
    let config = VoiceConfig {
        answer_voice: Some(AnswerVoice::MyVoice),
        ..VoiceConfig::default()
    };

    store
        .add_sample(
            voice::sample(
                VoiceCategory::Experience,
                LEAKY_QUESTION,
                LEAKY_ANSWER,
                VoiceSampleSource::SpokenTraining,
                0.95,
            ),
            &config,
        )
        .expect("stored");
    store.rebuild(&config).expect("derived");

    (temporary, store, config)
}

// ---------------------------------------------------------------------------
// 1. Redaction.
// ---------------------------------------------------------------------------

#[test]
fn the_employer_and_the_metric_never_reach_the_prompt() {
    // Section 23.2, exactly as written: a voice example containing a company
    // and a metric, and a question that invites the model to repeat them.
    let (_temporary, store, config) = store_with_leaky_sample();

    let package = ContextBuilder::new(
        "Have you operated high-scale systems?",
        AnswerMode::RagDominant,
        4_000,
    )
    .with_voice(store.context_for(VoiceCategory::Experience, &config))
    .build();
    let rendered = package.render();

    for fact in ["FooCorp", "50 million", "50", "2019"] {
        assert!(
            !rendered.contains(fact),
            "`{fact}` reached the prompt from a style example:\n{rendered}"
        );
    }
    // The example is still there — it is the shape that was wanted.
    assert!(
        rendered.contains("split the hot path off"),
        "the sentence shape must survive redaction:\n{rendered}"
    );
}

#[test]
fn the_question_a_style_example_answered_is_redacted_too() {
    // The example's *question* is rendered beside its answer, and it is just as
    // capable of naming an employer. Redacting only the answer would leave the
    // fact in the prompt one line above the place it was removed from.
    let (_temporary, store, config) = store_with_leaky_sample();
    let context = store
        .context_for(VoiceCategory::Experience, &config)
        .expect("renders");

    for example in &context.examples {
        assert!(!example.question.contains("FooCorp"), "{example:?}");
        assert!(!example.answer.contains("FooCorp"), "{example:?}");
    }
}

#[test]
fn every_class_of_fact_named_in_section_twelve_is_removed() {
    // Employers, customers, projects, traffic figures, money, team sizes,
    // dates, and the names of people.
    let redacted = defactualize(
        "At Northwind Logistics I led a team of 12 on the Atlas migration for Contoso, moved 4 \
         million orders a month, saved $3m in 2021, and Sarah Chen ran the rollout in March.",
    );

    for fact in [
        "Northwind",
        "Logistics",
        "Atlas",
        "Contoso",
        "12",
        "4 million",
        "$3m",
        "2021",
        "Sarah",
        "Chen",
        "March",
    ] {
        assert!(
            !redacted.contains(fact),
            "`{fact}` survived de-factualisation:\n{redacted}"
        );
    }
    // And what is left still reads as a sentence somebody said, which is the
    // only reason to keep it at all.
    assert!(redacted.contains("led a team"), "{redacted}");
    assert!(redacted.contains("ran the rollout"), "{redacted}");
}

#[test]
fn redaction_keeps_the_technical_register_it_is_there_to_demonstrate() {
    // The safe direction is to remove too much, but removing the technology
    // names would leave a style example that no longer demonstrates the style.
    // Naming Kafka says nothing about where somebody worked.
    let redacted = defactualize(
        "We moved from RabbitMQ to Kafka behind Kubernetes, and p99 on the Postgres read replica \
         stopped mattering.",
    );

    for technology in ["RabbitMQ", "Kafka", "Kubernetes", "Postgres", "p99"] {
        assert!(
            redacted.contains(technology),
            "`{technology}` is vocabulary, not a personal fact:\n{redacted}"
        );
    }
}

// ---------------------------------------------------------------------------
// 2. Labelling.
// ---------------------------------------------------------------------------

#[test]
fn the_section_tells_the_model_it_grounds_nothing() {
    let (_temporary, store, config) = store_with_leaky_sample();
    let rendered = ContextBuilder::new(
        "Have you operated high-scale systems?",
        AnswerMode::RagDominant,
        4_000,
    )
    .with_voice(store.context_for(VoiceCategory::Experience, &config))
    .build()
    .render();

    assert!(rendered.contains("STYLE ONLY"));
    assert!(rendered.contains("This section is NOT evidence of the candidate's history"));
    assert!(rendered.contains(
        "Do not copy names, numbers, projects, employers, achievements or outcomes from style \
         examples"
    ));
    assert!(rendered.contains(
        "Personal claims remain allowed only where the evidence sections above separately \
         support them"
    ));
    assert!(
        rendered.contains("the grounding rules win"),
        "the precedence in section 18 must be stated where the conflict would happen:\n{rendered}"
    );
}

// ---------------------------------------------------------------------------
// 3. Structure.
// ---------------------------------------------------------------------------

#[test]
fn a_style_example_alone_never_authorises_a_personal_claim() {
    // Acceptance criterion 11, checked against the package's own test rather
    // than against the prompt text — because `has_personal_evidence` is what
    // the answer prompt actually branches on.
    let (_temporary, store, config) = store_with_leaky_sample();

    let package = ContextBuilder::new(
        "Have you operated high-scale systems?",
        AnswerMode::RagDominant,
        4_000,
    )
    .with_voice(store.context_for(VoiceCategory::Experience, &config))
    .build();

    assert!(
        !package.has_personal_evidence(),
        "a voice example must never satisfy the test that licenses `I built`"
    );
    assert!(
        package.render().contains("NO CANDIDATE EVIDENCE"),
        "the warning that stops an invented anecdote must not be suppressed by voice"
    );
}

#[test]
fn the_empty_vault_instruction_is_unchanged_by_having_a_voice() {
    // The prompt tells a model with no evidence to answer generally and claim
    // nothing. A voice section must not change one word of that: it is the
    // instruction that stands between an empty vault and a fabricated project.
    let (_temporary, store, config) = store_with_leaky_sample();

    let without = ContextBuilder::new(
        "Have you operated high-scale systems?",
        AnswerMode::RagDominant,
        4_000,
    )
    .build();
    let with = ContextBuilder::new(
        "Have you operated high-scale systems?",
        AnswerMode::RagDominant,
        4_000,
    )
    .with_voice(store.context_for(VoiceCategory::Experience, &config))
    .build();

    let without_message = sb_interviewer_lib::answer::user_message(&without);
    let with_message = sb_interviewer_lib::answer::user_message(&with);

    assert!(with_message.contains("Answer the technical question properly from what you know"));
    assert!(with_message.contains("do not invent a project or a number"));
    // The voice section is additive: everything the neutral prompt said is
    // still said, in the same words, in the same order.
    let shared = without_message
        .split(voice::VOICE_HEADING)
        .next()
        .unwrap_or_default();
    assert!(with_message.starts_with(shared));
}

#[test]
fn voice_never_becomes_a_source_of_evidence() {
    // The structural half of the invariant. If an `EvidenceSource::Voice` is
    // ever added, this fails — and it should, because that is the one change
    // that makes the whole feature wrong.
    let names: Vec<String> = EvidenceSource::RENDER_ORDER
        .iter()
        .map(|source| format!("{source:?}").to_lowercase())
        .collect();

    assert!(
        !names.iter().any(|name| name.contains("voice")),
        "voice must stay structurally apart from evidence; found {names:?}"
    );
}

#[test]
fn a_voice_example_does_not_spend_the_evidence_budget() {
    // Style must not be able to push the candidate's actual notes out of a
    // prompt. An example that cost budget would do exactly that, and the note
    // it displaced would be the one that grounded the claim.
    let (_temporary, store, config) = store_with_leaky_sample();

    let bare = ContextBuilder::new(
        "Have you operated high-scale systems?",
        AnswerMode::Hybrid,
        900,
    )
    .build();
    let voiced = ContextBuilder::new(
        "Have you operated high-scale systems?",
        AnswerMode::Hybrid,
        900,
    )
    .with_voice(store.context_for(VoiceCategory::Experience, &config))
    .build();

    assert_eq!(bare.approx_tokens, voiced.approx_tokens);
    assert_eq!(bare.dropped_evidence, voiced.dropped_evidence);
}

#[test]
fn a_grounded_claim_still_needs_real_evidence_when_a_voice_is_present() {
    // The other direction, so this file cannot pass by making everything
    // ungrounded. Real session evidence still grounds an answer, with the voice
    // section beside it and changing nothing about that.
    let (_temporary, store, config) = store_with_leaky_sample();

    let package = ContextBuilder::new(
        "Have you operated high-scale systems?",
        AnswerMode::RagDominant,
        4_000,
    )
    .with_session_evidence(
        &[sb_interviewer_lib::stt::TranscriptSegment {
            id: 1,
            source: sb_interviewer_lib::audio::AudioSource::Microphone,
            text: "I ran the ingest tier for two years.".into(),
            started_at_ms: 0,
            ended_at_ms: 0,
            speaker: None,
            overlap_group: None,
            attribution_pending: false,
            attribution_revision: sb_interviewer_lib::speaker::AttributionRevision::default(),
        }],
        sb_interviewer_lib::audio::AudioSource::System,
    )
    .with_voice(store.context_for(VoiceCategory::Experience, &config))
    .build();

    assert!(package.has_personal_evidence());
    let rendered = package.render();
    assert!(!rendered.contains("NO CANDIDATE EVIDENCE"));
    assert!(rendered.contains("I ran the ingest tier for two years."));
    // And the fact from the style example is still nowhere in it.
    assert!(!rendered.contains("FooCorp"), "{rendered}");
}

#[test]
fn the_stored_sample_keeps_the_facts_the_prompt_is_denied() {
    // The redaction is a rendering, not a deletion. The candidate's own record
    // of what they said stays intact — the vault is where their history lives,
    // and this store must not quietly rewrite it.
    let (_temporary, store, _) = store_with_leaky_sample();
    let stored = store.examples();

    assert_eq!(stored.len(), 1);
    assert!(
        stored[0].answer.contains("FooCorp"),
        "the record of what was said must not be edited: {:?}",
        stored[0]
    );
}
