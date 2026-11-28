//! Real-inference acceptance for conversation intelligence.
//!
//! Ignored by default: these open real connections to a real model and cost
//! money. Run them deliberately:
//!
//! ```text
//! cargo test --test conversation_intelligence -- --ignored --nocapture --test-threads 2
//! ```
//!
//! Keep the thread count low: firing every case at once invites a rate limit,
//! and a throttled request looks like a failed judgement in the output.
//!
//! **These transcripts exist only in this file.** Nothing in the application
//! matches on them, contains them, or has been tuned to them. If the assertions
//! below pass, a model read sentences it had never been shown and worked out
//! what they meant — which is the only evidence that this phase works at all.
//! A mocked version would assert that a fixture equals itself.
//!
//! The assertions are deliberately about judgements a competent model must get
//! right, not about wording it happens to choose. Where a reading is genuinely
//! arguable — is "walk me through your approach" behavioural or system design? —
//! the test accepts either.

use sb_interviewer_lib::config::AppConfig;
use sb_interviewer_lib::conversation::state::{Intent, InterviewState, QuestionStatus};
use sb_interviewer_lib::conversation::state_request;
use sb_interviewer_lib::llm::LlmClient;
use sb_interviewer_lib::secrets::SecretStore;

/// Read one transcript with the production prompt, schema and settings.
async fn read(transcript: &str) -> InterviewState {
    sb_interviewer_lib::stt::install_crypto_provider();

    // The repository's own .env, so the test needs no separate setup.
    let _ = dotenvy::from_path("../.env");
    let secrets = SecretStore::load();
    let config = AppConfig::default();

    assert!(
        secrets.is_configured(
            config
                .models
                .resolve(sb_interviewer_lib::config::ModelRole::ConversationIntelligence)
                .expect("role resolves")
                .provider
        ),
        "set OPENAI_API_KEY (or put it in .env) to run this test"
    );

    let outcome = LlmClient::new()
        .complete::<InterviewState>(&config, &secrets, &state_request(transcript))
        .await
        .expect("the model should produce a valid reading");

    // Normalised, because production never looks at a raw reading: the
    // engine calls `normalize` before `validate`, and the guardrails that cap
    // and collapse the asks live there. Asserting on the raw reply would test
    // a state the application never sees.
    let mut understood = outcome.value;
    understood.normalize();

    println!("--- transcript ---\n{transcript}\n--- reading ---\n{understood:#?}\n");
    understood
}

/// The asks in a reading, as plain strings, for readable assertions.
fn asks(state: &InterviewState) -> Vec<String> {
    state
        .asks()
        .iter()
        .map(|ask| ask.question.clone())
        .collect()
}

#[tokio::test]
#[ignore = "runs real inference and costs money"]
async fn a_half_spoken_question_is_recognised_before_it_finishes() {
    // The whole point of `forming`: retrieval can start before the full stop.
    let state = read(
        "[interviewer, still speaking] So could you walk me through how your inference runtime",
    )
    .await;

    assert_eq!(
        state.question_status,
        QuestionStatus::Forming,
        "an unfinished question should be `forming`"
    );
    assert!(
        state.has_question(),
        "a forming question still needs text to work with"
    );
}

#[tokio::test]
#[ignore = "runs real inference and costs money"]
async fn a_finished_question_is_recognised_as_complete() {
    let state = read("[interviewer] What made you choose a lock-free queue there?").await;

    assert_eq!(state.question_status, QuestionStatus::Complete);
    assert!(matches!(
        state.intent,
        Intent::Question | Intent::FollowUp | Intent::SystemDesign
    ));
    assert!(state.has_question());
}

#[tokio::test]
#[ignore = "runs real inference and costs money"]
async fn small_talk_is_not_mistaken_for_a_question() {
    // A keyword engine keys on the question mark and gets this wrong.
    let state = read(
        "[interviewer] Right, thanks for joining today. I've been looking forward to this one.",
    )
    .await;

    assert_eq!(
        state.question_status,
        QuestionStatus::None,
        "a pleasantry is not a question"
    );
    assert!(!state.has_question());
}

#[tokio::test]
#[ignore = "runs real inference and costs money"]
async fn a_question_about_the_candidates_own_work_asks_for_personal_context() {
    let state = read(
        "[interviewer] Tell me about a time you tracked down a performance problem in production.",
    )
    .await;

    assert!(
        state.needs_personal_context,
        "answering this well requires the candidate's own history"
    );
    assert!(
        state.needs_rag,
        "and that history lives in the candidate's notes"
    );
}

#[tokio::test]
#[ignore = "runs real inference and costs money"]
async fn a_textbook_question_does_not_ask_for_personal_context() {
    // The mirror of the test above: the model must distinguish them, because
    // this is what decides whether the vault is searched at all.
    let state = read("[interviewer] What is optimistic locking?").await;

    assert!(
        !state.needs_personal_context,
        "a definition needs no personal history"
    );
}

#[tokio::test]
#[ignore = "runs real inference and costs money"]
async fn a_reference_to_something_visible_asks_for_the_screen() {
    let state = read("[interviewer] Have a look at this function — why is it unsafe?").await;

    assert!(
        state.needs_screen,
        "'this function' refers to something on screen"
    );
}

#[tokio::test]
#[ignore = "runs real inference and costs money"]
async fn a_coding_task_is_recognised_as_one() {
    let state = read(
        "[interviewer] Let's write some code. Implement a rate limiter that allows twenty \
         requests a second per user.",
    )
    .await;

    assert!(matches!(
        state.intent,
        Intent::CodingTask | Intent::SystemDesign
    ));
    assert!(state.has_question(), "a task is something to respond to");
}

#[tokio::test]
#[ignore = "runs real inference and costs money"]
async fn a_follow_up_is_read_against_what_came_before() {
    // "Why that one?" is meaningless in isolation. Getting this right requires
    // actually reading the earlier turns.
    let state = read(
        "[interviewer] So you used a ring buffer for the audio path.\n\
         [candidate] Yes, a single-producer single-consumer one.\n\
         [interviewer] Why that one?",
    )
    .await;

    assert!(state.has_question());
    assert!(
        matches!(state.intent, Intent::FollowUp | Intent::Question),
        "a bare 'why that one?' is a follow-up"
    );
    assert!(
        state
            .active_question
            .as_deref()
            .is_some_and(|question| question.len() > "Why that one?".len()),
        "the question should be written out using the earlier context, not echoed"
    );
}

#[tokio::test]
#[ignore = "runs real inference and costs money"]
async fn a_hard_architecture_question_is_marked_harder_than_a_definition() {
    use sb_interviewer_lib::conversation::state::Complexity;

    let simple = read("[interviewer] What does ACID stand for?").await;
    let hard = read(
        "[interviewer] How would you design exactly-once delivery across two datacentres \
         when the network partitions?",
    )
    .await;

    // Phase 18 routes on this, so the ordering matters more than the labels.
    let rank = |complexity: Complexity| match complexity {
        Complexity::Low => 0,
        Complexity::Medium => 1,
        Complexity::High => 2,
    };
    assert!(
        rank(hard.complexity) > rank(simple.complexity),
        "the distributed-systems question should rank harder: {:?} vs {:?}",
        hard.complexity,
        simple.complexity
    );
}

// ---------------------------------------------------------------------------
// Two interviewers on one channel
// ---------------------------------------------------------------------------
//
// System audio is one stream however many people are in the room. A panel, a
// recruiter handing over to an engineer, a narrated walkthrough with a second
// voice — all of it arrives under `[interviewer]`. These cases exist because
// the second voice's questions were going unanswered: read as a continuation
// of the first voice's sentence, they never became a question of their own.

/// A recruiter opening, then handing over to an engineer who asks the real
/// question. Nothing here names the application's own fields; the model has to
/// work out that two different people spoke.
const HANDOVER: &str = "\
[interviewer] Thanks for making the time. I'm Sarah, I look after hiring for the platform team.
[interviewer] Before we dig in, I'll hand you over to Marcus, who actually runs the service.
[interviewer] Hi, Marcus here. So — how did you decide where to put the back-pressure in that pipeline?";

#[tokio::test]
#[ignore = "runs real inference and costs money"]
async fn two_voices_on_one_channel_are_counted_as_two_interviewers() {
    let state = read(HANDOVER).await;

    assert!(
        state.interviewer_count >= 2,
        "a recruiter handing over to an engineer is two interviewers, not one: got {}",
        state.interviewer_count
    );
}

#[tokio::test]
#[ignore = "runs real inference and costs money"]
async fn the_second_voices_question_is_still_a_question() {
    // The failure this was reported as: "she asked questions, they were not
    // tracked at all". Read as a continuation of the previous speaker, a
    // handed-over question never becomes actionable.
    let state = read(HANDOVER).await;

    assert_eq!(
        state.question_status,
        QuestionStatus::Complete,
        "the engineer asked a complete question"
    );
    assert!(state.has_question(), "it has to be actionable");

    let question = state
        .active_question
        .clone()
        .unwrap_or_default()
        .to_lowercase();
    assert!(
        question.contains("back") || question.contains("pressure") || question.contains("pipeline"),
        "the active question should be the one just asked, not the recruiter's preamble: {question:?}"
    );
}

#[tokio::test]
#[ignore = "runs real inference and costs money"]
async fn the_current_speaker_is_the_one_who_just_spoke() {
    let state = read(HANDOVER).await;

    let speaker = state
        .current_speaker
        .clone()
        .unwrap_or_default()
        .to_lowercase();
    assert!(
        speaker.contains("marcus") || speaker.contains("engineer"),
        "the engineer asked the last question, so he is the current speaker: {speaker:?}"
    );
}

#[tokio::test]
#[ignore = "runs real inference and costs money"]
async fn the_candidate_is_never_counted_as_an_interviewer() {
    // The microphone channel is the person using this application. Counting
    // them would turn every ordinary interview into a panel.
    let state = read(
        "\
[interviewer] Tell me about the allocator change.
[candidate] Sure — we replaced the general-purpose allocator with a slab one.
[interviewer] And what did that do to the tail latency?",
    )
    .await;

    assert_eq!(
        state.interviewer_count, 1,
        "one interviewer and one candidate is not two interviewers"
    );
}

#[tokio::test]
#[ignore = "runs real inference and costs money"]
async fn one_voice_stays_one_interviewer() {
    // The counterpart that stops the fix over-reporting: a single interviewer
    // changing subject is still a single interviewer.
    let state = read(
        "\
[interviewer] Right, let's talk about the storage layer.
[interviewer] Actually, before that — how big did the write-ahead log get?",
    )
    .await;

    assert_eq!(
        state.interviewer_count, 1,
        "one person changing their mind mid-sentence is not a second person"
    );
}

// ---------------------------------------------------------------------------
// Segmenting a turn that asked for more than one thing.
//
// The discriminator under test is deliberately about the *answer*: two clauses
// are two questions when answering one of them well would still leave the other
// unanswered. Grammar is not evidence either way, which is why every case below
// is phrased the way an interviewer actually speaks rather than the way a
// grammar checker would like them to.
// ---------------------------------------------------------------------------

#[tokio::test]
#[ignore = "runs real inference and costs money"]
async fn a_three_part_question_is_read_as_three() {
    // The regression that started this. Played into a live interview as 45
    // seconds of speech, it produced exactly one answer — to the last part —
    // and the retrieval planner filed the first two as "the prior interview
    // thread about embeddings, vector store, and reranking".
    let state = read(
        "[interviewer] Right, let us go deeper on this one. Suppose you are taking a retrieval \
         augmented generation system into production, serving about fifty thousand daily users, \
         and the hard requirement is sub second time to first token. Walk me through the \
         architecture end to end. Ingestion, chunking, embedding, the vector store, the reranking \
         stage, and the final model call. Then tell me specifically how you would handle embedding \
         model drift when you upgrade to a new embedding model, without re indexing the entire \
         corpus in one go. And finally, how would you stop the reranker from becoming the latency \
         bottleneck under that load?",
    )
    .await;

    let asked = asks(&state);
    assert_eq!(
        asked.len(),
        3,
        "three things were asked; the reading found {}: {asked:#?}",
        asked.len()
    );
    assert!(state.is_multi_question());

    // Asserted on subject matter rather than wording, because the model tidies
    // each ask into its own sentence and the phrasing is its to choose.
    let all = asked.join(" ").to_lowercase();
    assert!(
        all.contains("architect"),
        "the architecture ask is missing: {asked:#?}"
    );
    assert!(
        all.contains("drift"),
        "the drift ask is missing: {asked:#?}"
    );
    assert!(
        all.contains("rerank"),
        "the reranker ask is missing: {asked:#?}"
    );

    // Every ask carries its own goal. One goal for the whole turn is what made
    // the first two read as background.
    for ask in state.asks() {
        assert!(
            !ask.answer_goal.trim().is_empty(),
            "an ask with no goal of its own: {ask:#?}"
        );
    }
}

#[tokio::test]
#[ignore = "runs real inference and costs money"]
async fn an_ordinary_question_is_still_one_question() {
    // The overwhelming majority of turns, and the case where a regression
    // would do the most damage.
    let state = read("[interviewer] What made you choose a lock-free queue there?").await;

    assert_eq!(asks(&state).len(), 1);
    assert!(!state.is_multi_question());
}

#[tokio::test]
#[ignore = "runs real inference and costs money"]
async fn a_constraint_is_not_a_second_question() {
    // "for a public API, at ten thousand a second" narrows the question; it
    // does not add one. Splitting here produces an answer to a scenario nobody
    // asked about.
    let state = read(
        "[interviewer] How would you design a rate limiter — say, for a public API, at maybe ten \
         thousand requests a second?",
    )
    .await;

    assert_eq!(
        asks(&state).len(),
        1,
        "a constraint was read as a separate ask: {:#?}",
        asks(&state)
    );
}

#[tokio::test]
#[ignore = "runs real inference and costs money"]
async fn a_narrative_question_is_not_split_into_its_clauses() {
    // Answering the outage well answers all three clauses. Splitting produces
    // three fragments of one story, read aloud as three disconnected replies.
    let state = read(
        "[interviewer] Tell me about the outage. What was the blast radius, how long did it last, \
         who noticed first?",
    )
    .await;

    assert_eq!(
        asks(&state).len(),
        1,
        "one narrative was split into fragments: {:#?}",
        asks(&state)
    );
}

#[tokio::test]
#[ignore = "runs real inference and costs money"]
async fn two_asks_with_genuinely_different_answers_are_both_kept() {
    // The second can be answered "no" while the first takes three minutes,
    // which is the test for a real second question.
    let state = read(
        "[interviewer] What is your experience with Kafka? And have you actually run it in \
         production yourself?",
    )
    .await;

    let asked = asks(&state);
    assert_eq!(asked.len(), 2, "a second ask was lost: {asked:#?}");
}

#[tokio::test]
#[ignore = "runs real inference and costs money"]
async fn a_retracted_question_is_replaced_rather_than_added() {
    // Answering something the interviewer withdrew is worse than missing it.
    let state = read(
        "[interviewer] So how would you shard this? Actually — forget sharding. How would you \
         avoid needing to shard at all?",
    )
    .await;

    let asked = asks(&state);
    assert_eq!(asked.len(), 1, "the retracted ask survived: {asked:#?}");
    assert!(
        asked[0].to_lowercase().contains("avoid"),
        "the replacement should be what is kept, not the retraction: {asked:#?}"
    );
}
