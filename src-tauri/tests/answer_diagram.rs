//! Real-inference acceptance for the diagram that follows an answer.
//!
//! Ignored by default: these open real connections to a real model and cost
//! money. Run them deliberately:
//!
//! ```text
//! cargo test --test answer_diagram -- --ignored --nocapture --test-threads 2
//! ```
//!
//! **The answers below exist only in this file.** Nothing in the application
//! matches on them, and the prompt has not been tuned to them. What passing
//! proves is the one thing no unit test can: that a model given the production
//! prompt and schema returns source in the grammar it declared, that
//! [`sanitise`] accepts what a real model actually writes rather than only what
//! the fixtures imagine it writes, and — the part most likely to rot — that it
//! declines when there is nothing to draw.
//!
//! That last case is the reason this file is worth its cost. A prompt that
//! drifts into drawing boxes for every answer would pass every unit test here,
//! because the decision to decline is the model's and nothing local can check
//! it.

use sb_interviewer_lib::answer::diagram::{self, DiagramGrammar};
use sb_interviewer_lib::config::{AppConfig, ModelRole};
use sb_interviewer_lib::llm::LlmClient;
use sb_interviewer_lib::privacy::Provenance;
use sb_interviewer_lib::secrets::SecretStore;

/// Ask for a diagram with the production prompt, schema and routing.
async fn draw(question: &str, answer: &str) -> Option<diagram::Diagram> {
    sb_interviewer_lib::stt::install_crypto_provider();

    // The repository's own .env, so the test needs no separate setup.
    let _ = dotenvy::from_path("../.env");
    let secrets = SecretStore::load();
    let config = AppConfig::default();

    assert!(
        secrets.is_configured(
            config
                .models
                .resolve(ModelRole::Diagram)
                .expect("the diagram role resolves")
                .provider
        ),
        "set OPENAI_API_KEY (or put it in .env) to run this test"
    );

    let drawn = diagram::plan(
        &LlmClient::new(),
        &config,
        &secrets,
        question,
        answer,
        Provenance::default(),
    )
    .await;

    match &drawn {
        Some(picture) => println!(
            "--- {question} ---\nkind: {} ({})\n{}\n",
            picture.kind, picture.grammar, picture.mermaid
        ),
        None => println!("--- {question} ---\n(no diagram)\n"),
    }
    drawn
}

/// An answer that is genuinely about a structure.
const ARCHITECTURE: &str = "\
I'd put a thin API gateway in front, mostly so authentication and rate limiting \
live in one place rather than in every service. Behind it there are three \
services: a session service that owns the interview state, an answer service \
that talks to the model providers, and an indexer that watches the vault and \
writes embeddings. The session and answer services share a Postgres instance \
for durable state, and the indexer writes into a separate vector store because \
its access pattern is completely different — big batch writes, then read-only \
similarity queries. Between the answer service and the indexer there's a queue, \
so a slow re-index can never block somebody waiting on an answer. The model \
providers themselves are external, and the answer service is the only thing \
allowed to reach them.";

/// An answer with no structure in it at all.
const BEHAVIOURAL: &str = "\
The hardest disagreement I've had was with a tech lead who wanted to ship a \
migration on a Friday afternoon. I didn't think the rollback story was good \
enough, and I said so in the review rather than in the corridor afterwards, \
which I think mattered. What I got wrong was the tone — I made it sound like I \
doubted his judgement rather than the timing. We ended up shipping on the \
Monday, and afterwards I asked him how he'd have raised it, which turned out to \
be a more useful conversation than the original one. Since then I try to \
separate the concern from the person much more explicitly.";

/// A call sequence, which is a different notation from boxes and arrows.
const AUTH: &str = "\
The desktop app opens the system browser at the authorization endpoint with \
PKCE, so the code verifier never leaves the machine. Keycloak authenticates the \
user and redirects back to a loopback listener the app spun up for exactly that \
purpose. The app then exchanges the authorization code plus the verifier for an \
access token and a refresh token at the token endpoint. From then on every call \
to the billing API carries the access token as a bearer header, and the API \
validates the signature against Keycloak's JWKS before it looks at the claims. \
When the access token expires the app refreshes it in the background.";

#[tokio::test]
#[ignore = "runs real inference and costs money"]
async fn an_architecture_answer_is_drawn_as_boxes_and_arrows() {
    let drawn = draw("How would you design the backend for this?", ARCHITECTURE)
        .await
        .expect("an answer describing three services and a queue has a diagram in it");

    // The kind is the model's judgement and several are defensible here —
    // system architecture, C4 container, a microservice map. What must hold is
    // that the source is in the grammar the kind declared, which is what the
    // overlay relies on.
    assert_eq!(
        diagram::sanitise(drawn.kind, &drawn.mermaid).as_deref(),
        Some(drawn.mermaid.as_str()),
        "what plan() returned must survive the validator unchanged"
    );
    assert!(
        drawn.mermaid.starts_with(drawn.grammar.as_str()),
        "the source must open with the grammar it declared"
    );
    assert!(
        drawn.mermaid.lines().count() >= 3,
        "a system with three services and a queue is not a two-line diagram"
    );
}

#[tokio::test]
#[ignore = "runs real inference and costs money"]
async fn a_story_about_a_colleague_is_not_drawn_at_all() {
    // The case that keeps the feature honest. Drawing boxes for this would be
    // worse than drawing nothing, and no local check can catch it.
    assert!(
        draw(
            "Tell me about a time you disagreed with someone.",
            BEHAVIOURAL
        )
        .await
        .is_none(),
        "a behavioural answer has no shape to draw"
    );
}

#[tokio::test]
#[ignore = "runs real inference and costs money"]
async fn a_call_sequence_is_drawn_in_a_sequence_grammar() {
    let drawn = draw("Walk me through your auth flow.", AUTH)
        .await
        .expect("a described call sequence has a diagram in it");

    // This one is worth asserting on the notation rather than only the kind:
    // an ordered exchange between parties drawn as a flowchart loses the thing
    // that makes it a flow, which is the order.
    assert_eq!(
        drawn.grammar,
        DiagramGrammar::Sequence,
        "an ordered exchange between parties belongs in a sequence diagram, \
         not a box diagram; the model chose {}",
        drawn.kind
    );
    assert_eq!(
        diagram::sanitise(drawn.kind, &drawn.mermaid).as_deref(),
        Some(drawn.mermaid.as_str())
    );
}
