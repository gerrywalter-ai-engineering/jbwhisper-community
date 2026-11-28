//! Deterministic HTTP fixtures exercise the real rewrite, retrieval, judge,
//! context and source-citation contracts without external providers.
use sb_interviewer_lib::{
    config::{AppConfig, ModelRole, Provider},
    context::ContextBuilder,
    conversation::{
        memory::{self, ConversationStore},
        Complexity, Intent, InterviewState, QuestionStatus, ScreenFidelity,
    },
    llm::{ChatMessage, ChatRequest, LlmClient},
    paths::AppPaths,
    retrieval::{self, AnswerMode},
    vault::VaultIndex,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

#[derive(Debug, serde::Deserialize)]
struct Answer {
    answer: String,
}

async fn server() -> (String, Arc<Mutex<Vec<Value>>>, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let capture = seen.clone();
    let task = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            let body = loop {
                let mut block = [0u8; 8192];
                let n = socket.read(&mut block).await.unwrap();
                if n == 0 {
                    break String::new();
                }
                bytes.extend_from_slice(&block[..n]);
                if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&bytes[..end]);
                    let len = head
                        .lines()
                        .find_map(|l| {
                            l.to_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if bytes.len() >= end + 4 + len {
                        break String::from_utf8(bytes[end + 4..end + 4 + len].to_vec()).unwrap();
                    }
                }
            };
            let req: Value = serde_json::from_str(&body).unwrap();
            capture.lock().unwrap().push(req.clone());
            let text = req["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|m| m["content"].as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let schema = req
                .pointer("/response_format/json_schema/name")
                .and_then(Value::as_str)
                .unwrap_or("");
            let current = text
                .split("CURRENT question: ")
                .nth(1)
                .unwrap_or("")
                .lines()
                .next()
                .unwrap_or("");
            let content=match schema {
   "standalone_question" => {
    let q=if current.contains("second") {"Explain Beta component implementation in System document"}
      else if current.contains("risks") {"What risks does Beta component have in System document"}
      else if current.contains("Where") {"Where exactly are Beta component risks written in System document"}
      else if current.contains("different") {"Compare Beta component with Alpha component in System document"}
      else {"Which Alpha and Beta components are involved in System document"};
    json!({"question":q,"entities":["Beta"],"unresolved_references":[]}).to_string()
   },
   "retrieval_plan" => json!({"needs_rag":true,"needs_session_memory":false,"needs_screen":false,"queries":["Alpha Beta risks"],"answer_mode":"rag_dominant","rationale":"source evidence"}).to_string(),
   "evidence_judgement" => {
    let ids=text.split("[id: ").skip(1).filter_map(|p|p.split(']').next()).collect::<Vec<_>>();
    json!({"sufficient":true,"selected_evidence_ids":ids,"missing_information":[],"contradictions":[],"confidence":1.0}).to_string()
   },
   "section_evidence" => {
    let user=req["messages"][1]["content"].as_str().unwrap();
    let mut passages=Vec::new();
    for part in user.split('\n').filter(|l|l.starts_with('[')) {
     let id=part.trim_start_matches('[').split(']').next().unwrap();
     // The marker at the END is deliberately selected, proving no prefix clipping.
     passages.push(json!({"id":id,"quotes":["Tail risk: Beta can overflow. Metric: 99 requests."]}));
    }
    json!({"passages":passages}).to_string()
   },
   _ => {
    let id=text.lines().filter(|line|line.starts_with('[')).find_map(|line|line.strip_prefix('[').and_then(|p|p.split(']').next()).filter(|id|id.len()>12)).unwrap_or("missing");
    json!({"answer":format!("Beta persists queued events and can overflow under load [{id}].")}).to_string()
   }
  };
            let response=json!({"choices":[{"message":{"content":content}}],"usage":{"prompt_tokens":1,"completion_tokens":1}}).to_string();
            let wire=format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",response.len(),response);
            socket.write_all(wire.as_bytes()).await.unwrap();
        }
    });
    (url, seen, task)
}
fn config() -> AppConfig {
    let mut c = AppConfig::default();
    for role in [
        ModelRole::RetrievalPlanner,
        ModelRole::EvidenceJudge,
        ModelRole::Fallback,
    ] {
        let mut spec = c.models.resolve(role).unwrap().clone();
        spec.provider = Provider::OpenAi;
        spec.fallback_provider = None;
        spec.fallback_model = None;
        spec.timeout_ms = 5000;
        c.models.overrides.insert(role, spec);
    }
    c.vault.embedding_provider = Provider::OpenRouter;
    c
}
fn state(q: &str, follow: bool) -> InterviewState {
    InterviewState {
        questions: vec![],
        intent: if follow {
            Intent::FollowUp
        } else {
            Intent::Question
        },
        question_status: QuestionStatus::Complete,
        is_new_question: true,
        active_question: Some(q.into()),
        answer_goal: Some(q.into()),
        constraints: vec![],
        topics: vec![],
        needs_rag: true,
        needs_personal_context: true,
        needs_session_memory: follow,
        needs_screen: false,
        screen_fidelity: ScreenFidelity::None,
        complexity: Complexity::Medium,
        confidence: 1.0,
        specialist_hints: vec![],
        interviewer_count: 1,
        current_speaker: None,
    }
}
#[tokio::test]
async fn actual_rewrite_retrieval_judge_and_persisted_six_turn_sequence() {
    let (url, seen, task) = server().await;
    let mut c = config();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("System.md"),"# System\n\n## Alpha\n\nAlpha validates requests.\n\n## Beta\n\nBeta persists queued events.\n\n## Risks\n\nBeta can overflow under load.\n").unwrap();
    c.vault.path = Some(root);
    let paths = AppPaths::rooted_at(dir.path().join("app"));
    paths.ensure().unwrap();
    let vault = VaultIndex::open(&paths).unwrap();
    vault.configure(&c.vault).unwrap();
    vault.rescan(&c.vault).await.unwrap();
    let secret =
        sb_interviewer_lib::secrets::SecretStore::from_pairs([(Provider::OpenAi, "test".into())])
            .with_base_url(Provider::OpenAi, &url);
    let client = LlmClient::new();
    let memory_path = vault.conversation_path().unwrap();
    for (i, question) in [
        "What is the document about?",
        "Which components are involved?",
        "Explain the second component deeper.",
        "What risks does it have?",
        "Where exactly is that written?",
        "How is it different from the first component?",
    ]
    .iter()
    .enumerate()
    {
        // Reopen on every turn: this tests persisted state rather than a held vector.
        let store = ConversationStore::open(&memory_path, &vault.identity().unwrap())
            .unwrap()
            .with_conversation("fixture".into());
        let parent = store.recent(1).unwrap();
        let mut turn = store.begin(question, &[]).unwrap();
        let q = if i > 0 {
            memory::resolve(
                &client,
                &c,
                &secret,
                question,
                &parent,
                "OLD HISTORY MUST NEVER BE SENT",
            )
            .await
            .unwrap()
            .question
        } else {
            question.to_string()
        };
        if i >= 2 {
            assert!(q.contains("Beta"));
            assert!(!retrieval::overview::is_overview(&q));
        }
        turn.resolved_question = q.clone();
        store.save(&turn).unwrap();
        let result = retrieval::run(&client, &vault, &c, &secret, &state(&q, i > 0), &q, vec![])
            .await
            .unwrap();
        assert!(!result.evidence.is_empty(), "turn {i}");
        assert!(result
            .evidence
            .iter()
            .all(|e| !sb_interviewer_lib::context::is_generated_answer(&e.path)));
        let package = ContextBuilder::new(&q, AnswerMode::RagDominant, 30000)
            .with_vault_evidence(&result.evidence)
            .build();
        let request = ChatRequest::new(
            ModelRole::Fallback,
            vec![
                ChatMessage::system(sb_interviewer_lib::answer::prompt::SYSTEM_PROMPT),
                ChatMessage::user(sb_interviewer_lib::answer::prompt::user_message(&package)),
            ],
        );
        let answer = client
            .complete::<Answer>(&c, &secret, &request)
            .await
            .unwrap()
            .value
            .answer;
        sb_interviewer_lib::answer::prompt::validate_source_citations(&answer, &package).unwrap();
        assert!(sb_interviewer_lib::answer::prompt::user_message(&package)
            .contains("never broaden into an overview"));
        turn.answer = answer;
        turn.status = "complete".into();
        turn.evidence_ids = result.evidence.iter().map(|e| e.id.clone()).collect();
        turn.active_documents = vec!["System.md".into()];
        store.save(&turn).unwrap();
    }
    let requests = seen.lock().unwrap();
    let rewrite: Vec<_> = requests
        .iter()
        .filter(|r| {
            r.pointer("/response_format/json_schema/name")
                .and_then(Value::as_str)
                == Some("standalone_question")
        })
        .collect();
    assert_eq!(rewrite.len(), 5);
    assert!(rewrite
        .iter()
        .all(|r| !r.to_string().contains("OLD HISTORY")));
    assert!(!rewrite
        .last()
        .unwrap()
        .to_string()
        .contains("What is the document about?"));
    task.abort();
}
#[tokio::test]
async fn hierarchy_reads_tail_of_large_sections_and_keeps_all_source_ids() {
    let (url, seen, task) = server().await;
    let c = config();
    let client = LlmClient::new();
    let secret =
        sb_interviewer_lib::secrets::SecretStore::from_pairs([(Provider::OpenAi, "test".into())])
            .with_base_url(Provider::OpenAi, &url);
    let chunks: Vec<_> = (0..12)
        .map(|n| {
            retrieval::overview::from_chunk(sb_interviewer_lib::vault::ScoredChunk {
                id: format!("chunk{n}"),
                path: "System.md".into(),
                heading_path: vec![format!("Section {n}")],
                text: format!(
                    "{}Tail risk: Beta can overflow. Metric: 99 requests.",
                    "ordinary words ".repeat(800)
                ),
                modified_at: "today".into(),
                score: 1.0,
            })
        })
        .collect();
    let evidence = retrieval::overview::hierarchical_evidence(&client, &c, &secret, &chunks)
        .await
        .unwrap();
    assert_eq!(evidence.len(), 12);
    assert!(evidence
        .iter()
        .all(|e| e.text.contains("Metric: 99 requests.")));
    assert_eq!(evidence.last().unwrap().id, "chunk11");
    let package = ContextBuilder::new("Give an overview", AnswerMode::RagDominant, 50000)
        .with_vault_evidence(&evidence)
        .build();
    assert_eq!(package.evidence.len(), 12);
    assert!(seen.lock().unwrap().len() > 1);
    task.abort();
}
