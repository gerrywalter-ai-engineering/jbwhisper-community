//! Durable, vault-scoped conversation state used by the existing answer pipeline.
//! Model answers are retained only to resolve references, never as source evidence.
use crate::config::{AppConfig, ModelRole};
use crate::error::{AppError, Result};
use crate::llm::client::JsonSchema;
use crate::llm::{ChatMessage, ChatRequest, LlmClient};
use crate::secrets::SecretStore;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::Path;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConversationTurn {
    pub conversation_id: String,
    pub turn_id: String,
    pub parent_turn_id: Option<String>,
    pub original_question: String,
    pub resolved_question: String,
    pub active_documents: Vec<String>,
    pub active_entities: Vec<String>,
    pub topics: Vec<String>,
    pub evidence_ids: Vec<String>,
    pub source_references: Vec<String>,
    pub answer: String,
    pub unresolved_references: Vec<String>,
    pub timestamp: String,
    pub status: String,
}

#[derive(Debug)]
pub struct ConversationStore {
    connection: Connection,
    vault_id: String,
    scope: Option<String>,
}
fn db_error(error: rusqlite::Error) -> AppError {
    AppError::internal(format!("conversation persistence failed: {error}"))
}
impl ConversationStore {
    pub fn open(path: &Path, vault_id: &str) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| AppError::io(parent, e))?;
        }
        let connection = Connection::open(path).map_err(db_error)?;
        connection
            .busy_timeout(std::time::Duration::from_secs(5))
            .map_err(db_error)?;
        connection.execute_batch("PRAGMA journal_mode=WAL;
            CREATE TABLE IF NOT EXISTS conversation_turns (
                sequence INTEGER PRIMARY KEY AUTOINCREMENT,
                vault_id TEXT NOT NULL, conversation_id TEXT NOT NULL,
                turn_id TEXT NOT NULL UNIQUE, data TEXT NOT NULL);
            CREATE INDEX IF NOT EXISTS conversation_history ON conversation_turns(vault_id, conversation_id, sequence);").map_err(db_error)?;
        Ok(Self {
            connection,
            vault_id: vault_id.into(),
            scope: None,
        })
    }
    #[must_use]
    pub fn with_conversation(mut self, id: String) -> Self {
        self.scope = Some(id);
        self
    }
    pub fn recent(&self, limit: usize) -> Result<Vec<ConversationTurn>> {
        let mut statement = self.connection.prepare(
            "SELECT data FROM conversation_turns WHERE vault_id=?1 AND (?3 IS NULL OR conversation_id=?3) ORDER BY sequence DESC LIMIT ?2").map_err(db_error)?;
        let rows = statement
            .query_map(params![self.vault_id, limit as i64, self.scope], |r| {
                r.get::<_, String>(0)
            })
            .map_err(db_error)?;
        let mut turns = Vec::new();
        for row in rows {
            let raw = row.map_err(db_error)?;
            turns.push(
                serde_json::from_str(&raw)
                    .map_err(|e| AppError::internal(format!("invalid saved conversation: {e}")))?,
            );
        }
        turns.reverse();
        Ok(turns)
    }
    pub fn save(&self, turn: &ConversationTurn) -> Result<()> {
        let data = serde_json::to_string(turn).map_err(|e| AppError::internal(e.to_string()))?;
        self.connection.execute("INSERT INTO conversation_turns(vault_id, conversation_id, turn_id, data) VALUES (?1,?2,?3,?4)
            ON CONFLICT(turn_id) DO UPDATE SET data=excluded.data WHERE vault_id=excluded.vault_id",
            params![self.vault_id, turn.conversation_id, turn.turn_id, data]).map_err(db_error)?;
        Ok(())
    }
    pub fn begin(&self, question: &str, topics: &[String]) -> Result<ConversationTurn> {
        let history = self.recent(1)?;
        let parent = history.last();
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| AppError::internal(e.to_string()))?
            .as_nanos()
            .to_string();
        let turn_id = blake3::hash(format!("{}:{timestamp}:{question}", self.vault_id).as_bytes())
            .to_hex()
            .to_string();
        let turn = ConversationTurn {
            conversation_id: self.scope.clone().unwrap_or_else(|| {
                parent.map_or_else(|| turn_id.clone(), |p| p.conversation_id.clone())
            }),
            turn_id,
            parent_turn_id: parent.map(|p| p.turn_id.clone()),
            original_question: question.into(),
            resolved_question: question.into(),
            active_documents: parent
                .map(|p| p.active_documents.clone())
                .unwrap_or_default(),
            active_entities: parent
                .map(|p| p.active_entities.clone())
                .unwrap_or_default(),
            topics: topics.to_vec(),
            timestamp,
            status: "resolving".into(),
            ..ConversationTurn::default()
        };
        self.save(&turn)?;
        Ok(turn)
    }
}

pub fn is_follow_up(question: &str) -> bool {
    let q = question.trim().to_lowercase();
    q == "why?"
        || q == "why"
        || q.split_whitespace().any(|w| {
            matches!(
                w.trim_matches(|c: char| !c.is_alphanumeric()),
                "it" | "this"
                    | "that"
                    | "they"
                    | "second"
                    | "first"
                    | "previous"
                    | "other"
                    | "deeper"
            )
        })
        || q.contains("tell me more")
        || q.contains("what are the risks")
        || q.contains("which components")
        || q.contains("where exactly")
}

pub fn history_context(history: &[ConversationTurn]) -> String {
    history.iter().rev().take(1).map(|t| format!(
        "Question: {}\nResolved question: {}\nGenerated answer (reference resolution ONLY, NOT authoritative evidence): {}\nActive documents: {}\nTopics/entities: {} / {}",
        t.original_question, t.resolved_question, t.answer.chars().take(4000).collect::<String>(),
        t.active_documents.join(", "), t.topics.join(", "), t.active_entities.join(", ")
    )).collect::<Vec<_>>().join("\n\n")
}

#[derive(Debug, Deserialize)]
pub struct ResolvedQuestion {
    pub question: String,
    pub entities: Vec<String>,
    pub unresolved_references: Vec<String>,
}

pub async fn resolve(
    client: &LlmClient,
    config: &AppConfig,
    secrets: &SecretStore,
    question: &str,
    history: &[ConversationTurn],
    _conversation: &str,
) -> Result<ResolvedQuestion> {
    let request = ChatRequest::new(ModelRole::RetrievalPlanner, vec![
        ChatMessage::system("Resolve the CURRENT user question into one standalone searchable question using ONLY the immediately previous turn when the current question cannot stand alone. Do not process, summarize or request the full history. Use the previous turn's document/topic state. Resolve it/this/that/they, ordinal points/components, comparisons, decisions and time references. Preserve the actual current ask. Prior generated answers help identify the referent but are NEVER authoritative source evidence. Do not answer the question. Do not invent referents: record any unresolved or ambiguous references explicitly. Keep the document name and resolved component/topic in the question. A request for depth, clarification or a specific risk must remain that specific request; never turn it into an overview or recap. Do not copy the previous question's overview intent."),
        ChatMessage::user(format!("CURRENT question: {question}\n\nImmediately previous turn, only for reference resolution:\n{}", history_context(history)))
    ]).with_schema(JsonSchema { name: "standalone_question".into(), schema: json!({
        "type":"object", "additionalProperties":false, "required":["question","entities","unresolved_references"],
        "properties": {"question":{"type":"string"},"entities":{"type":"array","items":{"type":"string"}},"unresolved_references":{"type":"array","items":{"type":"string"}}}
    })}).with_temperature(0.0).with_max_output_tokens(650);
    let resolved = client
        .complete::<ResolvedQuestion>(config, secrets, &request)
        .await?
        .value;
    if resolved.question.trim().is_empty() {
        return Err(AppError::validation(
            "query rewrite returned an empty standalone question",
        ));
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restart_retains_turn_chain_and_vaults_never_share_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("conversation.sqlite");
        let first_id;
        {
            let store = ConversationStore::open(&path, "test").unwrap();
            let mut turn = store
                .begin("What is the document about?", &["architecture".into()])
                .unwrap();
            turn.answer = "Components are A and B [source-1].".into();
            turn.status = "complete".into();
            turn.active_documents = vec!["system.md".into()];
            turn.evidence_ids = vec!["source-1".into()];
            store.save(&turn).unwrap();
            first_id = turn.turn_id;
        }
        let store = ConversationStore::open(&path, "test").unwrap();
        for question in [
            "Which components are involved?",
            "Explain the second component deeper.",
            "What risks does it have?",
            "Where exactly is that written?",
            "How is it different from the first component?",
        ] {
            assert!(is_follow_up(question));
            let turn = store.begin(question, &[]).unwrap();
            assert!(turn.parent_turn_id.is_some());
            assert_eq!(turn.active_documents, vec!["system.md"]);
            store.save(&turn).unwrap();
        }
        let history = store.recent(20).unwrap();
        assert_eq!(history.len(), 6);
        assert_eq!(
            history[1].parent_turn_id.as_deref(),
            Some(first_id.as_str())
        );
        assert!(history_context(&history).contains("NOT authoritative evidence"));
        assert!(ConversationStore::open(&path, "production")
            .unwrap()
            .recent(20)
            .unwrap()
            .is_empty());
    }
}
