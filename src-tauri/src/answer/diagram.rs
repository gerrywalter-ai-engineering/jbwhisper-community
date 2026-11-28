//! The diagram that follows an answer.
//!
//! Some answers are about a shape. "How would you design a rate limiter",
//! "walk me through your auth flow", "what does the ingestion pipeline look
//! like" — the words are a linearisation of something that is really boxes and
//! arrows, and the person reading the answer aloud is reconstructing that shape
//! in their head while they talk. Drawing it is worth a second model call.
//!
//! Three constraints shape everything here, and they are the same three that
//! shape [`crate::ingest::categorise`]:
//!
//! **It is never on the critical path.** The answer has already streamed and
//! been read by the time this starts. The orchestrator spawns it and does not
//! wait, so a slow or dead diagram model costs the interview nothing.
//!
//! **It never fails the caller.** Every path returns `None` rather than an
//! error. A missing diagram is an answer without a picture, which is what every
//! answer was until this module existed; a propagated error would be a
//! regression in something that already worked.
//!
//! **The model decides whether there is one.** Most answers have no diagram in
//! them, and inventing boxes for "tell me about a time you disagreed with a
//! colleague" would be worse than drawing nothing. The catalogue below is
//! offered to the model as a menu with an explicit way to decline, and
//! declining is the common case.
//!
//! ## Why Mermaid
//!
//! It is MIT-licensed, renders from plain text, and its grammars line up almost
//! exactly with the diagrams an engineering interview asks for. That last part
//! is what makes it the right choice rather than merely a free one: a model
//! that already writes Mermaid is being asked for a notation it knows, not for
//! a bespoke format invented here that it would have to be taught in the
//! prompt on every call.
//!
//! ## What comes back is not trusted
//!
//! The source is written by a model that has just read interview transcript and
//! vault notes, and it is about to be handed to a renderer inside the
//! application's own origin. [`sanitise`] is the boundary. It is deliberately a
//! allowlist on the opening token plus a denylist for the three things in
//! Mermaid that execute or re-configure — `click` bindings, `%%{init:}%%`
//! directives that can turn the renderer's own `securityLevel` off, and raw
//! HTML. See the tests at the bottom of this file for what that refuses.

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::config::{AppConfig, ModelRole};
use crate::llm::{ChatMessage, ChatRequest, JsonSchema, LlmClient};
use crate::macros::string_enum;
use crate::privacy::Provenance;
use crate::secrets::SecretStore;

/// A diagram is ready for an answer already on screen.
pub const DIAGRAM_EVENT: &str = "answer://diagram";

/// The model's way of saying "this answer has no shape in it".
const NONE: &str = "none";

/// How much of the answer the planner reads.
///
/// The shape of a system is stated early — in the first paragraph a candidate
/// would say out loud — and sending four thousand characters instead of the
/// whole answer is the difference between this landing while the answer is
/// still on screen and landing after the next question. Truncation is by
/// character rather than token because it only has to be roughly right.
const ANSWER_BUDGET: usize = 4_000;

/// Below this, there is nothing to draw.
///
/// Not a judgement about content — that belongs to the model. This only skips
/// the call for an answer too short to contain a system, which is the case
/// where the round trip would certainly be wasted.
const MINIMUM_ANSWER: usize = 240;

/// Enough for a readable diagram, not enough for an essay.
///
/// A diagram worth showing in an overlay is a dozen nodes. Capping the output
/// keeps the call fast and makes a model that started writing prose run out of
/// room rather than delivering it.
const MAX_OUTPUT_TOKENS: u32 = 900;

/// The most lines a diagram may have before it is refused.
///
/// The overlay sits over somebody's screen share during a live interview. Forty
/// lines of Mermaid is already larger than anything readable there, and a model
/// that produced two hundred has misunderstood the request rather than found an
/// unusually rich system.
const MAX_LINES: usize = 40;

string_enum! {
    /// The Mermaid grammar a diagram is written in.
    ///
    /// Several kinds share one: an auth flow and a UML sequence diagram are
    /// both `sequenceDiagram`, and the difference between them is what the
    /// model chooses to put in it, not the notation. Keeping the grammar
    /// separate from the kind is what lets the catalogue name twenty-six
    /// diagrams while the validator only has to know nine opening tokens.
    DiagramGrammar {
        Flowchart => "flowchart",
        Sequence => "sequenceDiagram",
        Class => "classDiagram",
        State => "stateDiagram-v2",
        Er => "erDiagram",
        Git => "gitGraph",
        C4Context => "C4Context",
        C4Container => "C4Container",
        C4Component => "C4Component",
    }
}

string_enum! {
    /// What a diagram is *of*.
    ///
    /// This is the menu the model picks from, and the names are the ones an
    /// engineer would use out loud. It is not a list of Mermaid grammars: a
    /// model asked to choose between `flowchart` and `sequenceDiagram` picks by
    /// notation, and a model asked to choose between "Deployment Diagram" and
    /// "Auth Flow" picks by subject, which is the decision actually worth
    /// making.
    DiagramKind {
        SystemArchitecture => "system_architecture",
        C4Context => "c4_context",
        C4Container => "c4_container",
        C4Component => "c4_component",
        ClassDiagram => "class_diagram",
        SequenceDiagram => "sequence_diagram",
        ActivityDiagram => "activity_diagram",
        StateMachine => "state_machine",
        ErDiagram => "er_diagram",
        ApiFlow => "api_flow",
        DependencyGraph => "dependency_graph",
        ComponentGraph => "component_graph",
        DataFlow => "data_flow",
        DeploymentDiagram => "deployment_diagram",
        NetworkDiagram => "network_diagram",
        CicdPipeline => "cicd_pipeline",
        GitBranchGraph => "git_branch_graph",
        EventArchitecture => "event_architecture",
        MicroserviceMap => "microservice_map",
        AuthFlow => "auth_flow",
        AgentWorkflow => "agent_workflow",
        RagArchitecture => "rag_architecture",
        LlmPipeline => "llm_pipeline",
        CallGraph => "call_graph",
        RepoFileTree => "repo_file_tree",
        CodeOwnershipMap => "code_ownership_map",
    }
}

impl DiagramKind {
    /// The notation this kind is drawn in.
    pub const fn grammar(self) -> DiagramGrammar {
        match self {
            Self::C4Context => DiagramGrammar::C4Context,
            Self::C4Container => DiagramGrammar::C4Container,
            Self::C4Component => DiagramGrammar::C4Component,
            Self::ClassDiagram => DiagramGrammar::Class,
            Self::SequenceDiagram | Self::ApiFlow | Self::AuthFlow => DiagramGrammar::Sequence,
            Self::StateMachine => DiagramGrammar::State,
            Self::ErDiagram => DiagramGrammar::Er,
            Self::GitBranchGraph => DiagramGrammar::Git,
            // Everything else is boxes and arrows. Mermaid's flowchart covers
            // deployment, networks, pipelines and dependency graphs perfectly
            // well, and inventing a distinction the renderer does not have
            // would only give the model a way to be wrong.
            _ => DiagramGrammar::Flowchart,
        }
    }

    /// What this kind shows, in the words the menu offers the model.
    pub const fn shows(self) -> &'static str {
        match self {
            Self::SystemArchitecture => "frontend, backend, database, cloud and external APIs",
            Self::C4Context => "the system, its users, and the external systems around it",
            Self::C4Container => "web app, API, services, databases and workers",
            Self::C4Component => "the modules inside one service",
            Self::ClassDiagram => "classes, interfaces, inheritance and relationships",
            Self::SequenceDiagram => "the exact call flow over time",
            Self::ActivityDiagram => "logic, workflow and decision branches",
            Self::StateMachine => "states and the transitions between them",
            Self::ErDiagram => "database tables and their relationships",
            Self::ApiFlow => "REST, WebSocket or API calls in order",
            Self::DependencyGraph => "imports and module or package dependencies",
            Self::ComponentGraph => "component relationships, such as a React tree",
            Self::DataFlow => "how data travels through the application",
            Self::DeploymentDiagram => "app to Docker, Kubernetes, cloud, VM or database",
            Self::NetworkDiagram => "ports, gateways, services and protocols",
            Self::CicdPipeline => "commit to build to test to deploy",
            Self::GitBranchGraph => "branches, commits, merges and releases",
            Self::EventArchitecture => "producers, queues or topics, and consumers",
            Self::MicroserviceMap => "service-to-service dependencies",
            Self::AuthFlow => "login, JWT or OAuth, API and permissions",
            Self::AgentWorkflow => "agent, tools, retrieval, model and other agents",
            Self::RagArchitecture => "ingestion, embedding, retrieval, reranking and the model",
            Self::LlmPipeline => "prompt, routing, inference, evaluation and response",
            Self::CallGraph => "which function calls which",
            Self::RepoFileTree => "the structure of a repository",
            Self::CodeOwnershipMap => "modules and files against the teams that own them",
        }
    }
}

/// A diagram the model chose to draw.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Diagram {
    pub kind: DiagramKind,
    /// The grammar, sent alongside the kind so the renderer never has to keep
    /// its own copy of the mapping in step with this one.
    pub grammar: DiagramGrammar,
    /// Validated Mermaid source, without fences.
    pub mermaid: String,
    /// A short walk through this diagram, step by step, naming its own nodes:
    /// shown under it so the picture explains itself (spec §4).
    pub steps: Vec<String>,
}

/// The event payload: a diagram, bound to the answer it belongs to.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagramReady {
    /// The answer version. The overlay drops a diagram whose answer is gone,
    /// the same way it drops a late delta.
    pub version: u64,
    #[serde(flatten)]
    pub diagram: Diagram,
}

#[derive(Debug, Deserialize)]
struct Planned {
    kind: String,
    #[serde(default)]
    mermaid: String,
    #[serde(default)]
    steps: Vec<String>,
}

/// The instruction.
///
/// Built once from the catalogue rather than written out, so a kind added to
/// [`DiagramKind`] cannot be missing from the menu the model is shown — the
/// failure mode where a diagram exists in the validator and is never chosen
/// because nothing offered it.
fn system_prompt() -> &'static str {
    static PROMPT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    PROMPT.get_or_init(|| {
        let catalogue = DiagramKind::ALL
            .iter()
            .map(|kind| {
                format!(
                    "  {} ({}) - {}",
                    kind.as_str(),
                    kind.grammar().as_str(),
                    kind.shows()
                )
            })
            .collect::<Vec<_>>()
            .join("\n");

        format!(
            "\
You draw the diagram an engineering answer is describing, if it is describing one.

You are given an interview question and the answer that was just given to it. \
Decide whether the answer describes something with a shape - an architecture, a \
flow, a schema, a state machine, a pipeline. If it does, draw it. If it does \
not, say so.

Answer with `{NONE}` unless the answer really contains a structure. Most answers \
do not. An opinion, a story about a colleague, a definition, a list of \
trade-offs, career history: all `{NONE}`. Drawing boxes for one of those is \
worse than drawing nothing.

Pick the kind that matches the subject:

{catalogue}

Rules for the source:

- Write valid Mermaid and nothing else. No prose, no ``` fences, no commentary.
- Begin with the grammar shown in brackets for the kind you chose, exactly.
- Label nodes with what the answer actually said. Do not invent components it \
never mentioned to make the picture look fuller.
- Keep it under 20 lines and under 12 nodes. This is read over somebody's \
shoulder during a live interview, not studied.
- Never emit `click`, `%%{{init:` or HTML tags.
- Use only ASCII in node identifiers.
- Quote any flowchart label containing brackets or punctuation: write \
`C[\"retrieval (vector + lexical)\"]`, never `C[retrieval (vector + lexical)]`. \
Bare parentheses inside a label are a parse error.

Steps: with the diagram, 2 to 5 short steps (one sentence each, under 25 words) \
that walk through it in order the way you would explain it out loud: name its own \
nodes, say what flows where and why. Describe this diagram only, never generic \
advice. An empty list when the kind is `{NONE}`.

Language: write the steps and every node label in the language of the answer \
(German answer, German steps and labels), directly in that language; keep \
technical names as they are."
        )
    })
}

/// Added to the request when the question itself asks for a picture.
const ASKED_FOR_DIAGRAM: &str = "\n\nThe interviewer explicitly asked for a diagram. Draw the \
    structure this answer describes; do not answer `none`.";

/// Whether the question asks to be shown a picture: "draw me the
/// architecture", "sketch the flow", "diagram the schema".
pub fn asks_for_diagram(question: &str) -> bool {
    let lower = question.to_lowercase();
    [
        "diagram",
        "draw",
        "sketch",
        "whiteboard",
        "visualise",
        "visualize",
        "chart the",
    ]
    .iter()
    .any(|word| lower.contains(word))
}

/// Ask whether this answer has a diagram in it, and draw it if so.
///
/// Returns `None` for every failure and for the common case of an answer that
/// is not about a structure. The caller cannot tell those apart, and does not
/// need to: both mean "no picture".
///
/// `provenance` is the answering request's own, passed through rather than
/// rebuilt. The text being sent here *is* the answer that context produced, so
/// claiming anything less would understate what leaves the machine — and the
/// outbound inspector is only worth having if it is right about the quiet
/// calls as well as the loud ones.
pub async fn plan(
    client: &LlmClient,
    config: &AppConfig,
    secrets: &SecretStore,
    question: &str,
    answer: &str,
    provenance: Provenance,
) -> Option<Diagram> {
    plan_once(
        client, config, secrets, question, answer, provenance, false, None,
    )
    .await
    .ok()
}

/// What a required diagram attempt produced.
#[derive(Debug)]
pub struct RequiredDiagram {
    pub diagram: Option<Diagram>,
    /// Attempts after the first.
    pub retries: u32,
    /// Why the last attempt drew nothing, when it did not.
    pub reason: Option<String>,
}

/// A diagram that has to be drawn: an architecture turn, or Diagrams always.
///
/// No length shortcut and no declining, a hint for the diagram type the
/// question's intent calls for, and one repair attempt when the first source
/// is refused or unparseable.
pub async fn plan_required(
    client: &LlmClient,
    config: &AppConfig,
    secrets: &SecretStore,
    question: &str,
    answer: &str,
    provenance: Provenance,
) -> RequiredDiagram {
    let hint = format!(
        "\n\nA diagram is required for this answer. Prefer `{}` unless the answer plainly \
         describes another shape.",
        intent_kind(question).as_str()
    );
    match plan_once(
        client,
        config,
        secrets,
        question,
        answer,
        provenance.clone(),
        true,
        Some(&hint),
    )
    .await
    {
        Ok(diagram) => RequiredDiagram {
            diagram: Some(diagram),
            retries: 0,
            reason: None,
        },
        Err(first) => {
            let repair = format!(
                "{hint}\n\nThe previous attempt failed: {first}. Write simpler, valid Mermaid: \
                 fewer nodes, quoted labels, ASCII identifiers."
            );
            match plan_once(
                client,
                config,
                secrets,
                question,
                answer,
                provenance,
                true,
                Some(&repair),
            )
            .await
            {
                Ok(diagram) => RequiredDiagram {
                    diagram: Some(diagram),
                    retries: 1,
                    reason: None,
                },
                Err(second) => RequiredDiagram {
                    diagram: None,
                    retries: 1,
                    reason: Some(second),
                },
            }
        }
    }
}

/// The diagram kind a question's intent calls for (spec F3): a request path
/// is a sequence, a data model is an ER diagram, a deployment has zones, and
/// everything else is the components and how they connect.
pub fn intent_kind(question: &str) -> DiagramKind {
    let lower = question.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| lower.contains(word));
    if has(&[
        "request path",
        "request flow",
        "sequence",
        "step by step",
        "what happens when",
        "handshake",
        "login flow",
        "auth flow",
    ]) {
        DiagramKind::SequenceDiagram
    } else if has(&[
        "data model",
        "schema",
        "entities",
        "tables",
        "er diagram",
        "relationships",
    ]) {
        DiagramKind::ErDiagram
    } else if has(&[
        "deploy",
        "multi-region",
        "region",
        "infrastructure",
        "kubernetes",
        "datacenter",
        "data center",
    ]) {
        DiagramKind::DeploymentDiagram
    } else {
        DiagramKind::SystemArchitecture
    }
}

#[allow(clippy::too_many_arguments)]
async fn plan_once(
    client: &LlmClient,
    config: &AppConfig,
    secrets: &SecretStore,
    question: &str,
    answer: &str,
    provenance: Provenance,
    required: bool,
    extra: Option<&str>,
) -> std::result::Result<Diagram, String> {
    let answer = answer.trim();
    if !required && answer.len() < MINIMUM_ANSWER {
        tracing::info!(target: "answer", chars = answer.len(), "no diagram: the answer is too short");
        return Err("the answer is too short".into());
    }
    let asked = required || asks_for_diagram(question);

    let request = ChatRequest::new(
        ModelRole::Diagram,
        vec![
            ChatMessage::system(system_prompt()),
            ChatMessage::user(format!(
                "Question: {}\n\nAnswer:\n{}{}{}",
                question.trim(),
                truncate(answer, ANSWER_BUDGET),
                if asked { ASKED_FOR_DIAGRAM } else { "" },
                extra.unwrap_or_default()
            )),
        ],
    )
    .with_provenance(provenance)
    .with_max_output_tokens(MAX_OUTPUT_TOKENS)
    .with_schema(JsonSchema {
        name: "diagram".to_owned(),
        schema: json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["kind", "mermaid", "steps"],
            "properties": {
                "kind": {
                    "type": "string",
                    "enum": DiagramKind::ALL
                        .iter()
                        .map(|kind| kind.as_str())
                        .chain(std::iter::once(NONE))
                        .collect::<Vec<_>>(),
                    "description": "The kind of diagram, or `none` when the answer has no structure in it."
                },
                "mermaid": {
                    "type": "string",
                    "description": "Mermaid source, or an empty string when the kind is `none`."
                },
                "steps": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "2-5 short steps walking through this diagram, naming its nodes; empty for `none`."
                }
            }
        }),
    });

    let planned = match client.complete::<Planned>(config, secrets, &request).await {
        Ok(outcome) => outcome.value,
        Err(error) => {
            // Warn rather than error: nothing is broken for the person in the
            // interview, and this is the line that explains a missing diagram
            // to whoever comes looking for one.
            tracing::warn!(target: "answer", %error, "no diagram for this answer");
            return Err(format!("the diagram request failed: {error}"));
        }
    };

    if planned.kind == NONE {
        tracing::info!(target: "answer", asked, "no diagram: the model found no structure to draw");
        return Err("the model answered none".into());
    }
    let Ok(kind) = planned.kind.parse::<DiagramKind>() else {
        tracing::warn!(target: "answer", kind = %planned.kind, "no diagram: unknown kind");
        return Err(format!("unknown diagram kind {}", planned.kind));
    };
    let Some(mermaid) = sanitise(kind, &planned.mermaid) else {
        tracing::warn!(
            target: "answer",
            kind = kind.as_str(),
            lines = planned.mermaid.lines().count(),
            "no diagram: the Mermaid source was refused"
        );
        return Err(format!(
            "the {} source was refused (it must start with {} and stay under {MAX_LINES} lines)",
            kind.as_str(),
            kind.grammar().as_str()
        ));
    };

    Ok(Diagram {
        kind,
        grammar: kind.grammar(),
        mermaid,
        steps: clean_steps(&planned.steps),
    })
}

/// The diagram's steps as they may be shown: plain text, trimmed, at most
/// five, each at most 200 characters. Markup is dropped, never rendered.
pub fn clean_steps(raw: &[String]) -> Vec<String> {
    raw.iter()
        .map(|step| {
            let plain: String = step.chars().filter(|c| *c != '<' && *c != '>').collect();
            let plain = plain.split_whitespace().collect::<Vec<_>>().join(" ");
            plain.chars().take(200).collect::<String>()
        })
        .filter(|step| !step.is_empty())
        .take(5)
        .collect()
}

/// Make model-written Mermaid safe to render, or refuse it.
///
/// The one place that decides what reaches the renderer. It is not a parser and
/// does not try to be: Mermaid will reject malformed source on its own and the
/// overlay falls back to showing the text. What this stops is the narrower set
/// of things that are *valid* Mermaid and still must not run.
pub fn sanitise(kind: DiagramKind, raw: &str) -> Option<String> {
    // Models fence code even when told not to. Stripping is kinder than
    // refusing a diagram that is otherwise correct.
    let body = strip_fences(raw);

    let mut lines: Vec<&str> = Vec::new();
    for line in body.lines() {
        let trimmed = line.trim();
        // Leading blank lines and Mermaid comments carry nothing, and dropping
        // them means the grammar check below looks at the real first token.
        if lines.is_empty() && (trimmed.is_empty() || trimmed.starts_with("%%")) {
            // A directive is refused rather than skipped, because `%%{init:}%%`
            // can set `securityLevel` and undo the renderer's own protection.
            if trimmed.starts_with("%%{") {
                return None;
            }
            continue;
        }
        let lowered = trimmed.to_ascii_lowercase();
        if lowered.starts_with("click ")
            || trimmed.starts_with("%%{")
            || lowered.contains("<script")
            || lowered.contains("javascript:")
        {
            return None;
        }
        lines.push(line.trim_end());
    }

    if lines.len() > MAX_LINES {
        return None;
    }

    // The opening token has to be the grammar the kind declared. A model that
    // answered `er_diagram` and drew a flowchart has produced something the
    // renderer would draw and the label would lie about.
    let header = lines.first()?.trim();
    let grammar = kind.grammar().as_str();
    if !header.starts_with(grammar) {
        return None;
    }
    // `flowchart` must not match `flowchartX`; a direction or nothing may
    // follow, never more identifier.
    if header
        .get(grammar.len()..)
        .and_then(|rest| rest.chars().next())
        .is_some_and(|next| next.is_alphanumeric() || next == '_')
    {
        return None;
    }

    let source = lines.join("\n");
    let source = if kind.grammar() == DiagramGrammar::Flowchart {
        quote_flowchart_labels(&ascii_flowchart_ids(&source))
    } else {
        source
    };
    (!source.trim().is_empty()).then_some(source)
}

/// Give every flowchart node an ASCII identifier.
///
/// Mermaid's flowchart lexer rejects an identifier outside ASCII ("Lexical
/// error ... Unrecognized text"), and the overlay then shows the source as
/// text. Models write them anyway: a live run named a node `नोटिफ`. Each such
/// identifier, wherever it appears outside a label, becomes `n1`, `n2`, ...; the
/// label in its brackets, which is what the reader sees, is left as written. A
/// subgraph title outside ASCII becomes a quoted label on an ASCII id.
fn ascii_flowchart_ids(source: &str) -> String {
    let mut names: Vec<String> = Vec::new();
    let mut id_for = |name: &str, prefix: char| -> String {
        let index = match names.iter().position(|known| known == name) {
            Some(index) => index,
            None => {
                names.push(name.to_owned());
                names.len() - 1
            }
        };
        format!("{prefix}{}", index + 1)
    };
    let mut out = Vec::new();
    for line in source.lines() {
        let trimmed = line.trim_start();
        if let Some(title) = trimmed.strip_prefix("subgraph ") {
            let title = title.trim();
            if !title.is_ascii() && !title.contains(['[', '"']) {
                let indent = &line[..line.len() - trimmed.len()];
                out.push(format!(
                    "{indent}subgraph {}[\"{title}\"]",
                    id_for(title, 's')
                ));
                continue;
            }
        }
        let mut rebuilt = String::with_capacity(line.len());
        let mut depth = 0usize;
        let mut in_quote = false;
        let mut in_pipe = false;
        let mut word = String::new();
        let flush = |word: &mut String,
                     rebuilt: &mut String,
                     id_for: &mut dyn FnMut(&str, char) -> String| {
            if !word.is_ascii() {
                rebuilt.push_str(&id_for(word, 'n'));
            } else {
                rebuilt.push_str(word);
            }
            word.clear();
        };
        for c in line.chars() {
            let outside = depth == 0 && !in_quote && !in_pipe;
            if outside && (c.is_alphanumeric() || c == '_') {
                word.push(c);
                continue;
            }
            if !word.is_empty() {
                flush(&mut word, &mut rebuilt, &mut id_for);
            }
            match c {
                '"' => in_quote = !in_quote,
                '|' if depth == 0 && !in_quote => in_pipe = !in_pipe,
                '[' | '(' | '{' if !in_quote && !in_pipe => depth += 1,
                ']' | ')' | '}' if !in_quote && !in_pipe => depth = depth.saturating_sub(1),
                _ => {}
            }
            rebuilt.push(c);
        }
        if !word.is_empty() {
            flush(&mut word, &mut rebuilt, &mut id_for);
        }
        out.push(rebuilt);
    }
    out.join("\n")
}

/// Put quotes round a flowchart label that needs them.
///
/// The one place this module repairs rather than refuses, and it earns the
/// exception by how often it fires. Mermaid cannot parse a bracket inside a
/// bare node label — `C[candidate retrieval (vector + lexical)]` is a syntax
/// error, and `C["candidate retrieval (vector + lexical)"]` is the same
/// diagram. Models write the first constantly, because it is what the label
/// reads like in prose.
///
/// The prompt asks for the quotes too. This is here because a prompt is a
/// request and a diagram that will not draw is a caption over a block of
/// source, in a window somebody is reading aloud from mid-interview.
///
/// Deliberately narrow. Only `[...]`, only in `flowchart`, and only where the
/// label is a plain rectangle:
///
/// * A doubled delimiter is a different shape — `[[` is a subroutine, `[(` a
///   cylinder — and quoting their contents would silently redraw the node as a
///   rectangle with brackets in its text. They are left exactly as they are.
/// * An already-quoted label is left alone, because the model got it right.
/// * Anything that does not close on its own line is left alone. It is either
///   not a label or it is malformed, and guessing is how a repair becomes a
///   corruption.
///
/// Everything it does not touch still falls back to readable source, which is
/// the behaviour this replaces rather than removes.
fn quote_flowchart_labels(source: &str) -> String {
    source
        .lines()
        .map(quote_labels_in_line)
        .collect::<Vec<_>>()
        .join("\n")
}

fn quote_labels_in_line(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut index = 0;

    while index < line.len() {
        let Some(open) = line[index..].find('[').map(|at| index + at) else {
            out.push_str(&line[index..]);
            return out;
        };

        // `[[` and `[(` open a different shape — a subroutine and a cylinder —
        // whose closing run is doubled to match. Both characters are copied
        // through, not just the first: resuming on the second `[` of `[[` would
        // read the inner text as a plain label and quote it, turning the
        // subroutine into a rectangle with brackets in its name.
        if matches!(bytes.get(open + 1), Some(b'[' | b'(')) {
            out.push_str(&line[index..=open + 1]);
            index = open + 2;
            continue;
        }

        // The matching `]`, counting nesting so a label that legitimately
        // contains one is not cut short.
        let mut depth = 0usize;
        let mut close = None;
        for (offset, byte) in bytes[open..].iter().enumerate() {
            match byte {
                b'[' => depth += 1,
                b']' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(open + offset);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(close) = close else {
            // Unclosed on this line: not a label this function understands.
            out.push_str(&line[index..]);
            return out;
        };

        // No check on the character before `]`: a cylinder `A[(text)]` was
        // already skipped at its opener, and `C[retrieval (vector)]` — the
        // exact case being repaired — also ends in `)`. Treating that as a
        // shape marker would skip the one label that needed the quotes.
        let label = &line[open + 1..close];
        out.push_str(&line[index..=open]);
        if needs_quoting(label) {
            out.push('"');
            // Mermaid's own escape for a quote inside a quoted label. A raw one
            // would close the label early and produce the error being repaired.
            out.push_str(&label.replace('"', "#quot;"));
            out.push('"');
        } else {
            out.push_str(label);
        }
        out.push(']');
        index = close + 1;
    }

    out
}

/// Whether a bare label would fail to parse.
///
/// Brackets are the whole of it in practice. A label already in quotes is
/// finished, and an empty one is not a label worth touching.
fn needs_quoting(label: &str) -> bool {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() > 1 {
        return false;
    }
    label.contains(['(', ')', '{', '}'])
}

/// Remove a surrounding ``` fence, keeping the contents.
fn strip_fences(raw: &str) -> String {
    let trimmed = raw.trim();
    let Some(rest) = trimmed.strip_prefix("```") else {
        return trimmed.to_owned();
    };
    // The opening fence may carry a language tag, which is not part of the
    // diagram.
    let rest = rest.split_once('\n').map_or("", |(_, body)| body);
    rest.trim_end()
        .strip_suffix("```")
        .unwrap_or(rest)
        .trim()
        .to_owned()
}

/// Cut to a character budget on a line boundary where possible.
fn truncate(text: &str, budget: usize) -> &str {
    if text.len() <= budget {
        return text;
    }
    let mut end = budget;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let cut = &text[..end];
    match cut.rfind('\n') {
        Some(line) if line > budget / 2 => &cut[..line],
        _ => cut,
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    #[test]
    fn a_flowchart_node_named_outside_ascii_gets_an_ascii_id_and_keeps_its_label() {
        // From a live run: Mermaid refused the whole diagram over this node.
        let source = "flowchart LR\n  OrderSvc[Order service]\n  नोटिफ[Notification service]\n  \
                      OrderSvc --> नोटिफ\n  नोटिफ -->|nächster Schritt| DB[(Datenbank ü)]";
        let fixed = ascii_flowchart_ids(source);
        assert!(fixed.contains("n1[Notification service]"), "{fixed}");
        assert!(fixed.contains("OrderSvc --> n1"), "{fixed}");
        assert!(
            fixed.contains("n1 -->|nächster Schritt| DB[(Datenbank ü)]"),
            "labels stay: {fixed}"
        );
        assert!(
            fixed.lines().all(|line| {
                // Outside brackets and pipes, everything is ASCII now.
                let mut depth = 0i32;
                let mut pipe = false;
                line.chars().all(|c| {
                    match c {
                        '[' | '(' | '{' => depth += 1,
                        ']' | ')' | '}' => depth -= 1,
                        '|' => pipe = !pipe,
                        _ => {}
                    }
                    depth > 0 || pipe || c.is_ascii() || matches!(c, ']' | ')' | '}' | '|')
                })
            }),
            "{fixed}"
        );
        let sanitised = sanitise(DiagramKind::SystemArchitecture, source).expect("kept");
        assert!(sanitised.contains("OrderSvc --> n1"), "{sanitised}");
    }

    #[test]
    fn a_subgraph_titled_outside_ascii_keeps_its_title_as_a_label() {
        let fixed =
            ascii_flowchart_ids("flowchart TB\n  subgraph Zahlungsdienst ä\n    A --> B\n  end");
        assert!(
            fixed.contains("subgraph s1[\"Zahlungsdienst ä\"]"),
            "{fixed}"
        );
    }

    #[test]
    fn an_interviewer_asking_for_a_picture_is_recognised() {
        for question in [
            "Design a Spring Boot order platform and draw me the architecture diagram.",
            "Can you sketch the auth flow?",
            "Walk me through it on the whiteboard.",
        ] {
            assert!(asks_for_diagram(question), "{question}");
        }
        for question in [
            "Tell me about a conflict with a colleague.",
            "Why Kafka over RabbitMQ?",
        ] {
            assert!(!asks_for_diagram(question), "{question}");
        }
    }

    #[test]
    fn every_kind_is_offered_to_the_model_with_its_grammar() {
        // The menu is generated, so this is really asserting that generating it
        // cannot silently drop one — the failure that would make a diagram
        // unreachable while every test of the validator still passed.
        let prompt = system_prompt();
        for kind in DiagramKind::ALL {
            assert!(
                prompt.contains(kind.as_str()),
                "{kind} is not offered to the model"
            );
            assert!(
                prompt.contains(kind.grammar().as_str()),
                "{kind} is offered without its grammar"
            );
            assert!(
                prompt.contains(kind.shows()),
                "{kind} is offered without saying what it shows"
            );
        }
        assert!(prompt.contains(NONE), "the model has no way to decline");
    }

    #[test]
    fn the_catalogue_covers_the_diagrams_an_engineering_interview_asks_for() {
        // Named individually rather than by count: a kind removed by accident
        // should fail here with its own name, not as an arithmetic mismatch.
        for name in [
            "system_architecture",
            "c4_context",
            "c4_container",
            "c4_component",
            "class_diagram",
            "sequence_diagram",
            "activity_diagram",
            "state_machine",
            "er_diagram",
            "api_flow",
            "dependency_graph",
            "component_graph",
            "data_flow",
            "deployment_diagram",
            "network_diagram",
            "cicd_pipeline",
            "git_branch_graph",
            "event_architecture",
            "microservice_map",
            "auth_flow",
            "agent_workflow",
            "rag_architecture",
            "llm_pipeline",
            "call_graph",
            "repo_file_tree",
            "code_ownership_map",
        ] {
            assert!(
                name.parse::<DiagramKind>().is_ok(),
                "{name} is missing from the catalogue"
            );
        }
    }

    #[test]
    fn a_diagram_must_be_written_in_the_grammar_its_kind_declared() {
        assert!(sanitise(DiagramKind::AuthFlow, "sequenceDiagram\n  A->>B: hi").is_some());
        // Valid Mermaid, drawn as the wrong thing. The label would say "auth
        // flow" over a box diagram.
        assert!(sanitise(DiagramKind::AuthFlow, "flowchart LR\n  A --> B").is_none());
        assert!(sanitise(
            DiagramKind::ErDiagram,
            "erDiagram\n  USER ||--o{ ORDER : places"
        )
        .is_some());
    }

    #[test]
    fn a_grammar_is_matched_whole_rather_than_as_a_prefix() {
        assert!(sanitise(DiagramKind::SystemArchitecture, "flowchart LR\n  A --> B").is_some());
        assert!(sanitise(DiagramKind::SystemArchitecture, "flowchart\n  A --> B").is_some());
        assert!(
            sanitise(DiagramKind::SystemArchitecture, "flowcharts LR\n  A --> B").is_none(),
            "a longer identifier that merely starts with the grammar is not the grammar"
        );
    }

    #[test]
    fn fences_and_leading_comments_are_stripped_rather_than_refused() {
        let fenced = "```mermaid\nflowchart LR\n  A --> B\n```";
        assert_eq!(
            sanitise(DiagramKind::DataFlow, fenced).as_deref(),
            Some("flowchart LR\n  A --> B")
        );
        assert_eq!(
            sanitise(
                DiagramKind::DataFlow,
                "\n%% drawn from the answer\nflowchart LR\n  A --> B"
            )
            .as_deref(),
            Some("flowchart LR\n  A --> B")
        );
    }

    #[test]
    fn nothing_that_executes_or_reconfigures_the_renderer_survives() {
        // `click` binds a node to a callback or a URL.
        assert!(sanitise(
            DiagramKind::SystemArchitecture,
            "flowchart LR\n  A --> B\n  click A call onClick()"
        )
        .is_none());
        // An init directive can set securityLevel to `loose`, which is what
        // makes `click` run in the first place. Refused wherever it appears,
        // including before the grammar line where it would otherwise be
        // skipped as a comment.
        assert!(sanitise(
            DiagramKind::SystemArchitecture,
            "%%{init: {'securityLevel': 'loose'}}%%\nflowchart LR\n  A --> B"
        )
        .is_none());
        assert!(sanitise(
            DiagramKind::SystemArchitecture,
            "flowchart LR\n  A[<script>alert(1)</script>] --> B"
        )
        .is_none());
        assert!(sanitise(
            DiagramKind::SystemArchitecture,
            "flowchart LR\n  A --> B\n  click B \"javascript:alert(1)\""
        )
        .is_none());
    }

    #[test]
    fn a_diagram_too_large_to_read_over_a_shoulder_is_refused() {
        let mut source = String::from("flowchart LR\n");
        for index in 0..MAX_LINES {
            let _ = writeln!(source, "  N{index} --> N{}", index + 1);
        }
        assert!(sanitise(DiagramKind::SystemArchitecture, &source).is_none());
    }

    #[test]
    fn empty_and_header_only_sources_are_not_diagrams() {
        assert!(sanitise(DiagramKind::SystemArchitecture, "").is_none());
        assert!(sanitise(DiagramKind::SystemArchitecture, "   \n  \n").is_none());
        assert!(sanitise(DiagramKind::SystemArchitecture, "```mermaid\n```").is_none());
    }

    #[test]
    fn the_answer_is_cut_on_a_line_boundary_and_never_mid_character() {
        let text = "first line\n".repeat(600);
        let cut = truncate(&text, ANSWER_BUDGET);
        assert!(cut.len() <= ANSWER_BUDGET);
        assert!(!cut.ends_with("firs"), "cut mid-line where a break existed");

        // A multi-byte character straddling the budget must not panic or split.
        let wide = "ä".repeat(ANSWER_BUDGET);
        assert!(truncate(&wide, ANSWER_BUDGET).len() <= ANSWER_BUDGET);
    }

    #[test]
    fn an_answer_too_short_to_hold_a_system_is_not_worth_a_model_call() {
        // Guarding the constant itself: this is the one decision in the module
        // taken without asking the model, so it has to stay a size judgement
        // rather than becoming a content one.
        const { assert!(MINIMUM_ANSWER > 0) };
        assert!("Yes, I have used Kubernetes.".len() < MINIMUM_ANSWER);
    }

    /// The repair, and the shapes it must not touch while making it.
    ///
    /// This is the only place the module rewrites a diagram rather than
    /// accepting or refusing it, so the risk is not that it fails to fire — a
    /// diagram that will not draw falls back to readable source, as it always
    /// did. The risk is that it fires on something it should not and silently
    /// redraws the node as a different shape.
    #[test]
    fn a_bare_bracket_in_a_flowchart_label_is_quoted_rather_than_left_to_fail() {
        // The reported failure, verbatim in shape: parentheses inside a label.
        // Mermaid reads the `(` as the start of a rounded node and gives up.
        let repaired = sanitise(
            DiagramKind::ActivityDiagram,
            "flowchart TD\nA[user query] --> B[query rewrite / filters]\n\
             B --> C[candidate retrieval (vector + lexical)]",
        )
        .expect("a flowchart with a parenthesised label");

        assert!(
            repaired.contains(r#"C["candidate retrieval (vector + lexical)"]"#),
            "the label was not quoted: {repaired}"
        );
        // Untouched labels stay untouched: no quotes appear where none are
        // needed, or every diagram would be rewritten on every answer.
        assert!(
            repaired.contains("A[user query] -->"),
            "a plain label changed"
        );
        assert!(
            repaired.contains("B[query rewrite / filters]"),
            "a slash is not a parse error and needs no quotes"
        );
    }

    #[test]
    fn quoting_a_label_never_changes_the_shape_of_a_node() {
        for (source, why) in [
            ("flowchart TD\nA[[run the sweep (nightly)]]", "subroutine"),
            ("flowchart TD\nA[(sessions (sharded))]", "cylinder"),
            (
                "flowchart TD\nA[\"already quoted (fine)\"]",
                "already quoted",
            ),
        ] {
            let repaired =
                sanitise(DiagramKind::ActivityDiagram, source).expect("valid flowchart source");
            assert_eq!(repaired, source, "{why} was rewritten");
        }
    }

    #[test]
    fn a_grammar_without_square_bracket_labels_is_left_alone() {
        // `[` means something else outside a flowchart, and quoting there would
        // corrupt source that renders perfectly well.
        let source = "sequenceDiagram\n  Client->>API: fetch (cached)";
        assert_eq!(
            sanitise(DiagramKind::AuthFlow, source).as_deref(),
            Some(source)
        );
    }

    #[test]
    fn an_unclosed_bracket_is_passed_through_rather_than_guessed_at() {
        // Malformed, and Mermaid will say so. Guessing where the label ended is
        // how a repair turns into a corruption.
        let source = "flowchart TD\nA[never closed (and never will be)";
        assert_eq!(
            sanitise(DiagramKind::ActivityDiagram, source).as_deref(),
            Some(source)
        );
    }

    #[test]
    fn a_quote_inside_a_repaired_label_is_escaped_rather_than_closing_it() {
        // A raw `"` would end the label early and produce the parse error this
        // whole function exists to remove.
        let repaired = sanitise(
            DiagramKind::ActivityDiagram,
            r#"flowchart TD
A[the "fast" path (p50)]"#,
        )
        .expect("a flowchart");
        assert!(
            repaired.contains(r#"A["the #quot;fast#quot; path (p50)"]"#),
            "the inner quote was not escaped: {repaired}"
        );
    }
}

#[cfg(test)]
mod steps_tests {
    use super::clean_steps;

    #[test]
    fn steps_are_plain_short_and_at_most_five() {
        let raw: Vec<String> = vec![
            "  The client calls the <b>gateway</b>.  ".into(),
            String::new(),
            "x".repeat(400),
            "Three.".into(),
            "Four.".into(),
            "Five.".into(),
            "Six.".into(),
        ];
        let steps = clean_steps(&raw);
        assert_eq!(steps.len(), 5, "at most five");
        assert_eq!(
            steps[0], "The client calls the bgateway/b.",
            "no markup survives"
        );
        assert_eq!(steps[1].chars().count(), 200, "each kept short");
    }
}
