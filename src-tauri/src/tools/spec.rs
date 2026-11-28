//! What the model is allowed to ask for.
//!
//! These definitions are the entire surface. There is no "run this query", no
//! "read this file", no escape hatch — a model can ask for a search or a named
//! note and nothing else, and every argument is validated locally before any
//! of it touches the disk.
//!
//! Limits are clamped rather than rejected. A model asking for a thousand
//! results has misjudged, not misbehaved, and failing the call would cost an
//! interview turn; clamping gives it a useful answer and the truth about how
//! many it got.

use serde_json::{json, Value};

use crate::error::{AppError, Result};
use crate::macros::string_enum;

string_enum! {
    /// Every tool the retrieval layer exposes.
    ToolName {
        SearchVault => "search_vault",
        SearchVaultMulti => "search_vault_multi",
        GetNote => "get_note",
        GetNoteSection => "get_note_section",
        SearchSession => "search_session",
        GetRecentTurns => "get_recent_turns",
        GetPreviousQuestions => "get_previous_questions",
        GetCandidateProfile => "get_candidate_profile",
        GetProjectContext => "get_project_context",
        GetCurrentScreenContext => "get_current_screen_context",
        CaptureSelectedScreen => "capture_selected_screen",
    }
}

/// Ceiling on any `limit` argument.
pub const MAX_LIMIT: usize = 25;
/// Used when a model omits `limit`.
pub const DEFAULT_LIMIT: usize = 6;
/// Ceiling on how many queries one `search_vault_multi` may carry.
pub const MAX_QUERIES: usize = 5;

impl ToolName {
    pub const fn reads_vault(self) -> bool {
        matches!(
            self,
            Self::SearchVault
                | Self::SearchVaultMulti
                | Self::GetNote
                | Self::GetNoteSection
                | Self::GetCandidateProfile
                | Self::GetProjectContext
        )
    }

    pub const fn reads_session(self) -> bool {
        matches!(
            self,
            Self::SearchSession | Self::GetRecentTurns | Self::GetPreviousQuestions
        )
    }

    pub const fn reads_screen(self) -> bool {
        matches!(
            self,
            Self::GetCurrentScreenContext | Self::CaptureSelectedScreen
        )
    }

    /// The developer-defined functions that may be exposed to Responses.
    ///
    /// This is intentionally an explicit allow-list even though it currently
    /// contains the whole registry. Hosted collaboration actions are provider
    /// owned and can therefore never become local tools by sharing a name.
    pub const APPROVED_RESPONSES: &'static [Self] = &[
        Self::SearchVault,
        Self::SearchVaultMulti,
        Self::GetNote,
        Self::GetNoteSection,
        Self::SearchSession,
        Self::GetRecentTurns,
        Self::GetPreviousQuestions,
        Self::GetCandidateProfile,
        Self::GetProjectContext,
        Self::GetCurrentScreenContext,
        Self::CaptureSelectedScreen,
    ];

    /// One-line description, shown to the model.
    pub const fn purpose(self) -> &'static str {
        match self {
            Self::SearchVault => {
                "Search the candidate's own notes. Use this whenever an answer needs their real \
                 projects, decisions, measurements or incidents."
            }
            Self::SearchVaultMulti => {
                "Search the notes for several phrasings at once. Cheaper and better than three \
                 separate searches when you are unsure which wording will match."
            }
            Self::GetNote => {
                "Read a whole note by its vault-relative path, as returned by a search."
            }
            Self::GetNoteSection => {
                "Read one section of a note by its heading, when the search result showed the \
                 heading but you need the rest of it."
            }
            Self::SearchSession => "Search what has already been said in this interview.",
            Self::GetRecentTurns => "Read the most recent lines of this interview verbatim.",
            Self::GetPreviousQuestions => {
                "List the questions asked so far in this interview, most recent last."
            }
            Self::GetCandidateProfile => {
                "Read the candidate's profile notes: background, roles and headline experience."
            }
            Self::GetProjectContext => "Read what the notes say about one named project.",
            Self::GetCurrentScreenContext => {
                "Read the newest revision-bound screen analysis already held in the local rolling \
                 cache. This never returns screenshot pixels."
            }
            Self::CaptureSelectedScreen => {
                "Refresh the selected display in the local screen cache. Use only when the cached \
                 frame is absent or stale; this never returns screenshot pixels."
            }
        }
    }

    /// JSON schema for this tool's arguments.
    pub fn parameters(self) -> Value {
        let limit = json!({
            "type": "integer",
            "minimum": 1,
            "maximum": MAX_LIMIT,
            "description": "How many results to return. Clamped to a sensible maximum."
        });

        match self {
            Self::SearchVault | Self::SearchSession => object(
                json!({
                    "query": { "type": "string", "description": "What to look for, in natural language or keywords." },
                    "limit": limit,
                }),
                &["query"],
            ),
            Self::SearchVaultMulti => object(
                json!({
                    "queries": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 1,
                        "maxItems": MAX_QUERIES,
                        "description": "Several phrasings of the same information need."
                    },
                    "limit_per_query": limit,
                }),
                &["queries"],
            ),
            Self::GetNote => object(
                json!({
                    "path": {
                        "type": "string",
                        "description": "Vault-relative path, exactly as a search result reported it."
                    },
                }),
                &["path"],
            ),
            Self::GetNoteSection => object(
                json!({
                    "path": { "type": "string", "description": "Vault-relative path." },
                    "heading": { "type": "string", "description": "The heading of the section to read." },
                }),
                &["path", "heading"],
            ),
            Self::GetRecentTurns | Self::GetPreviousQuestions => {
                object(json!({ "limit": limit }), &[])
            }
            Self::GetProjectContext => object(
                json!({
                    "project": { "type": "string", "description": "The project's name." },
                    "limit": limit,
                }),
                &["project"],
            ),
            Self::GetCandidateProfile
            | Self::GetCurrentScreenContext
            | Self::CaptureSelectedScreen => object(json!({}), &[]),
        }
    }

    /// The definition in the shape the chat-completions API expects.
    pub fn definition(self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": self.as_str(),
                "description": self.purpose(),
                "parameters": self.parameters(),
            }
        })
    }

    /// The strict Responses API function-tool shape.
    ///
    /// OpenAI strict mode requires every declared property to be present. A
    /// locally optional value is represented as nullable instead of omitted;
    /// `tools::execute` continues to apply its established default when it sees
    /// null. See the official function-calling strict-mode contract.
    pub fn responses_definition(self) -> Value {
        json!({
            "type": "function",
            "name": self.as_str(),
            "description": self.purpose(),
            "parameters": self.strict_parameters(),
            "strict": true,
        })
    }

    /// Strict Chat Completions function-tool shape used by the provider-neutral
    /// bounded orchestration loop.
    pub fn chat_strict_definition(self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": self.as_str(),
                "description": self.purpose(),
                "parameters": self.strict_parameters(),
                "strict": true,
            }
        })
    }

    pub fn strict_parameters(self) -> Value {
        let mut parameters = self.parameters();
        let originally_required = parameters["required"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let property_names = parameters["properties"]
            .as_object()
            .map(|properties| properties.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default();

        if let Some(properties) = parameters["properties"].as_object_mut() {
            for (name, schema) in properties {
                if !originally_required
                    .iter()
                    .any(|required| required.as_str() == Some(name.as_str()))
                {
                    make_nullable(schema);
                }
            }
        }
        parameters["required"] = json!(property_names);
        parameters["additionalProperties"] = json!(false);
        parameters
    }

    /// Provider schema enforcement is not an authority boundary. Validate the
    /// exact registered argument surface again before reserving budget or
    /// entering the executor.
    pub fn validate_arguments(self, arguments: &Value) -> Result<()> {
        let object = arguments.as_object().ok_or_else(|| {
            AppError::validation(format!("arguments for `{self}` must be a JSON object"))
        })?;
        let parameters = self.parameters();
        let properties = parameters["properties"]
            .as_object()
            .expect("tool properties are objects");
        if let Some(extra) = object.keys().find(|key| !properties.contains_key(*key)) {
            return Err(AppError::validation(format!(
                "`{self}` does not accept argument `{extra}`"
            )));
        }

        for required in parameters["required"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if object.get(required).is_none_or(Value::is_null) {
                return Err(AppError::validation(format!(
                    "`{required}` is required for `{self}`"
                )));
            }
        }

        for (name, value) in object {
            if value.is_null() {
                continue;
            }
            match name.as_str() {
                "query" | "path" | "heading" | "project" if !value.is_string() => {
                    return Err(AppError::validation(format!(
                        "`{name}` for `{self}` must be a string"
                    )));
                }
                "limit" | "limit_per_query" if !value.is_u64() => {
                    return Err(AppError::validation(format!(
                        "`{name}` for `{self}` must be an integer or null"
                    )));
                }
                "queries"
                    if !value.as_array().is_some_and(|queries| {
                        (1..=MAX_QUERIES).contains(&queries.len())
                            && queries.iter().all(Value::is_string)
                    }) =>
                {
                    return Err(AppError::validation(format!(
                        "`queries` for `{self}` must contain one to {MAX_QUERIES} strings"
                    )));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// Every tool definition, for a request that offers the model tools.
pub fn definitions() -> Vec<Value> {
    ToolName::ALL.iter().map(|name| name.definition()).collect()
}

/// Only the reviewed local read surfaces, in the Responses wire shape.
pub fn responses_definitions() -> Vec<Value> {
    ToolName::APPROVED_RESPONSES
        .iter()
        .map(|name| name.responses_definition())
        .collect()
}

fn make_nullable(schema: &mut Value) {
    let Some(object) = schema.as_object_mut() else {
        return;
    };
    let Some(kind) = object.get_mut("type") else {
        return;
    };
    if let Some(name) = kind.as_str().map(str::to_owned) {
        *kind = json!([name, "null"]);
    }
}

fn object(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_has_a_definition_the_api_can_accept() {
        for name in ToolName::ALL {
            let definition = name.definition();
            assert_eq!(definition["type"], "function");
            assert_eq!(definition["function"]["name"], name.as_str());
            assert!(
                !definition["function"]["description"]
                    .as_str()
                    .unwrap_or_default()
                    .is_empty(),
                "{name} needs a description the model can act on"
            );
            assert_eq!(definition["function"]["parameters"]["type"], "object");
        }
    }

    #[test]
    fn the_full_set_is_offered() {
        assert_eq!(definitions().len(), ToolName::ALL.len());
    }

    #[test]
    fn no_tool_accepts_arguments_it_did_not_declare() {
        // An open schema is how a path argument sneaks in somewhere it is not
        // sandboxed.
        for name in ToolName::ALL {
            assert_eq!(
                name.parameters()["additionalProperties"],
                false,
                "{name} must not accept extra arguments"
            );
        }
    }

    #[test]
    fn searches_require_something_to_search_for() {
        let required = ToolName::SearchVault.parameters()["required"].clone();
        assert_eq!(required, json!(["query"]));

        let required = ToolName::GetNoteSection.parameters()["required"].clone();
        assert_eq!(required, json!(["path", "heading"]));
    }

    #[test]
    fn tools_that_need_no_arguments_require_none() {
        for name in [
            ToolName::GetCandidateProfile,
            ToolName::GetCurrentScreenContext,
            ToolName::CaptureSelectedScreen,
        ] {
            assert_eq!(name.parameters()["required"], json!([]));
        }
    }

    #[test]
    fn screen_refresh_is_a_strict_pixel_free_tool() {
        let definition = ToolName::CaptureSelectedScreen.definition();
        assert_eq!(definition["function"]["name"], "capture_selected_screen");
        assert_eq!(definition["function"]["parameters"]["required"], json!([]));
        assert_eq!(
            definition["function"]["parameters"]["additionalProperties"],
            false
        );
        let description = definition["function"]["description"]
            .as_str()
            .expect("description");
        assert!(description.contains("never returns screenshot pixels"));
    }

    #[test]
    fn limits_are_bounded_in_the_schema_as_well_as_in_code() {
        let limit = &ToolName::SearchVault.parameters()["properties"]["limit"];
        assert_eq!(limit["maximum"], MAX_LIMIT);
        assert_eq!(limit["minimum"], 1);
    }

    #[test]
    fn tool_names_round_trip() {
        for name in ToolName::ALL {
            assert_eq!(name.as_str().parse::<ToolName>().expect("parses"), *name);
        }
        assert!("delete_everything".parse::<ToolName>().is_err());
    }

    #[test]
    fn responses_tools_follow_the_official_strict_contract() {
        for definition in responses_definitions() {
            assert_eq!(definition["type"], "function");
            assert_eq!(definition["strict"], true);
            let parameters = &definition["parameters"];
            assert_eq!(parameters["additionalProperties"], false);
            let mut required = parameters["required"]
                .as_array()
                .expect("required array")
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>();
            let mut properties = parameters["properties"]
                .as_object()
                .expect("properties")
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>();
            required.sort_unstable();
            properties.sort_unstable();
            assert_eq!(required, properties);
        }
    }

    #[test]
    fn locally_optional_strict_fields_are_required_and_nullable() {
        let parameters = ToolName::SearchVault.strict_parameters();
        assert_eq!(parameters["required"], json!(["limit", "query"]));
        assert_eq!(
            parameters["properties"]["limit"]["type"],
            json!(["integer", "null"])
        );
    }

    #[test]
    fn local_validation_rejects_unknown_arguments() {
        let error = ToolName::GetCandidateProfile
            .validate_arguments(&json!({"path": "secret"}))
            .expect_err("extra argument must be rejected");
        assert!(error.to_string().contains("does not accept"));
    }
}
