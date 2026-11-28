//! Real-inference acceptance for adding things to the Second Brain.
//!
//! ```text
//! cargo test --test acceptance_ingest -- --ignored --nocapture --test-threads 1
//! ```
//!
//! A document goes in, a model writes it up, the note lands in a real vault,
//! the real indexer picks it up, and a real retrieval finds it. That last step
//! is the one that matters: a note that is written but not findable is the same
//! as not having added it, and only a real search proves otherwise.
//!
//! The document is written here and nowhere else, so a passing run means a
//! model read text it had never seen and produced something the retrieval stack
//! could then locate.

mod support;

use sb_interviewer_lib::conversation::{Complexity, Intent, InterviewState, QuestionStatus};
use sb_interviewer_lib::ingest;
use sb_interviewer_lib::llm::LlmClient;
use sb_interviewer_lib::retrieval::retrieval_loop;

/// A CV extract, as plain text with the layout noise a real one carries.
const CV: &str = "\
ALEX EXAMPLE — CURRICULUM VITAE                                     page 1 of 3
--------------------------------------------------------------------------------

EXPERIENCE

Staff Engineer, Northwind Systems (2021 - present)
 * Owned the inference runtime. Tail latency was the recurring complaint: p99
   sat at 410ms against a p50 of 38ms.
 * Traced the gap to allocator pressure in the tokeniser. Replaced the
   per-request arena with a pooled slab allocator and moved tokenisation off
   the request thread. p99 fell to 74ms; p50 was unchanged.
 * Rejected an earlier proposal to widen the batch window - it improved
   throughput and made p99 worse, and was reverted after two days.

Senior Engineer, Cadence Pay (2018 - 2021)
 * Moved settlement from a nightly batch to an event stream over eight months.
 * Idempotency was the hard part: the batch could be re-run safely, the stream
   could not. Every consumer needed a dedupe key derived from the transaction
   rather than from the message.

                                                    alex@example.com | page 2
";

fn state(question: &str) -> InterviewState {
    InterviewState {
        intent: Intent::Question,
        question_status: QuestionStatus::Complete,
        is_new_question: true,
        // One ask, matching the head. A turn that asked one thing renders
        // exactly as it did before multi-ask turns existed.
        questions: vec![sb_interviewer_lib::conversation::AskedQuestion {
            question: question.to_owned(),
            answer_goal: "Answer the question.".to_owned(),
            asked_by: None,
        }],
        active_question: Some(question.to_owned()),
        answer_goal: Some("Answer the question.".into()),
        constraints: Vec::new(),
        topics: Vec::new(),
        needs_rag: true,
        needs_personal_context: true,
        needs_session_memory: false,
        needs_screen: false,
        screen_fidelity: sb_interviewer_lib::conversation::ScreenFidelity::None,
        complexity: Complexity::Medium,
        confidence: 0.9,
        specialist_hints: Vec::new(),
        interviewer_count: 1,
        current_speaker: None,
    }
}

#[tokio::test]
#[ignore = "real inference"]
async fn a_document_becomes_a_note_that_retrieval_can_find() {
    let Some(secrets) = support::secrets() else {
        support::skip("no provider credential configured");
        return;
    };
    // An empty vault, so anything found afterwards came from this test.
    let Some(vault) = support::Vault::with_notes(&[("Seed.md", "# Seed\n\nPlaceholder.\n")]).await
    else {
        return;
    };

    let source = vault.data.path().join("alex-cv.txt");
    std::fs::write(&source, CV).expect("wrote the source document");

    let before = vault.index.status().stats;
    println!("before: {} files, {} chunks", before.files, before.chunks);

    let client = LlmClient::new();
    let ingested = ingest::ingest_file(&client, &vault.index, &vault.config, &secrets, &source)
        .await
        .expect("the document was ingested");

    println!(
        "note: {} ({})\nsummary: {}\ntopics: {:?}",
        ingested.path, ingested.bytes, ingested.summary, ingested.topics
    );
    println!(
        "after: {} files, {} chunks, {} embedded",
        ingested.vault_files, ingested.vault_chunks, ingested.embedded_chunks
    );

    // --- it landed in the vault ---------------------------------------------
    assert!(
        std::path::Path::new(&ingested.path)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md")),
        "the note is not markdown: {}",
        ingested.path
    );
    let written = vault.path().join(&ingested.path);
    assert!(written.is_file(), "no file at {}", written.display());

    let markdown = std::fs::read_to_string(&written).expect("readable");
    println!("--- note ---\n{markdown}\n---");

    assert!(markdown.starts_with("---\n"), "no frontmatter");
    assert!(markdown.contains("source: alex-cv.txt"));
    assert!(markdown.contains("\n## "), "no headings to index");

    // --- the facts survived --------------------------------------------------
    // These are what an interview answer would be built from; a write-up that
    // loses them has produced a nice-looking useless note.
    for fact in ["410", "74", "38"] {
        assert!(
            markdown.contains(fact),
            "the note dropped `{fact}ms`, which is the number the answer needs:\n{markdown}"
        );
    }
    assert!(
        markdown.to_lowercase().contains("alloc") || markdown.to_lowercase().contains("tokenis"),
        "the note dropped the cause"
    );

    // --- the layout noise did not ---------------------------------------------
    assert!(
        !markdown.contains("page 1 of 3") && !markdown.contains("page 2"),
        "page furniture was kept as if it were content"
    );

    // --- the index grew --------------------------------------------------------
    assert!(
        ingested.vault_files > before.files,
        "the index did not see the new note"
    );
    assert!(ingested.vault_chunks > before.chunks);

    // --- and retrieval can actually find it ------------------------------------
    // The point of the whole exercise. A note that is written but not findable
    // is the same as not having added it.
    let question = "What was the tail latency before and after the allocator change?";
    let result = retrieval_loop::run(
        &client,
        &vault.index,
        &vault.config,
        &secrets,
        &state(question),
        &format!("[interviewer] {question}"),
        Vec::new(),
    )
    .await
    .expect("the retrieval loop ran");

    let found: Vec<&str> = result
        .evidence
        .iter()
        .map(|item| item.path.as_str())
        .collect();
    println!("retrieved: {found:?}");

    assert!(
        found.iter().any(|path| *path == ingested.path),
        "the note was written and indexed but retrieval did not find it; it \
         chose {found:?}"
    );

    let evidence: String = result
        .evidence
        .iter()
        .map(|item| item.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        evidence.contains("74"),
        "the chunk that came back does not carry the answer:\n{evidence}"
    );
}

#[tokio::test]
#[ignore = "real inference"]
async fn a_finished_interview_becomes_a_note() {
    use sb_interviewer_lib::audio::AudioSource;
    use sb_interviewer_lib::session::{SessionEvent, SessionStore};

    let Some(secrets) = support::secrets() else {
        support::skip("no provider credential configured");
        return;
    };
    let Some(vault) = support::Vault::with_notes(&[("Seed.md", "# Seed\n\nPlaceholder.\n")]).await
    else {
        return;
    };

    let sessions = vault.data.path().join("sessions");
    let store = SessionStore::create(&sessions, "acceptance").expect("session opened");

    store
        .append(SessionEvent::Transcript {
            at_ms: 1_000,
            source: AudioSource::System,
            text: "What was the hardest part of the payments migration?".into(),
            speaker: None,
            overlap_group: None,
            attribution_pending: false,
            attribution_revision: sb_interviewer_lib::speaker::AttributionRevision::default(),
        })
        .expect("appended");
    store
        .append(SessionEvent::Answer {
            at_ms: 4_000,
            question: "What was the hardest part of the payments migration?".into(),
            text: "Idempotency. The nightly batch could be re-run safely and the \
                   event stream could not, so every consumer needed a dedupe key \
                   derived from the transaction rather than the message."
                .into(),
            grounded: true,
            evidence_ids: vec!["vc_1".into()],
        })
        .expect("appended");

    let path = store.path().to_path_buf();
    drop(store);

    let summary = ingest::session::summarise(&path).expect("summarised");
    assert!(summary.worth_saving, "a real interview should be offered");

    let ingested = ingest::session::ingest_session(
        &LlmClient::new(),
        &vault.index,
        &vault.config,
        &secrets,
        &path,
    )
    .await
    .expect("the interview was written up");

    let markdown = std::fs::read_to_string(vault.path().join(&ingested.path)).expect("readable");
    println!("--- interview note ---\n{markdown}\n---");

    assert!(
        ingested.path.starts_with("Interviews/"),
        "an interview belongs with the other interviews: {}",
        ingested.path
    );
    assert!(
        markdown.to_lowercase().contains("idempoten"),
        "the note lost what was actually said"
    );
    assert!(
        markdown.contains("## "),
        "no headings, so the note chunks badly"
    );
}
