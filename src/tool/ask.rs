//! The `ask` tool: a question to the user (M42).
//!
//! Declared here so the model sees the schema, but answering needs the event stream and the
//! answer channel, so `ReactLoop` intercepts the call before normal execution (like `agent`
//! and `exit_plan`). Read-only: it needs no approval.

use crate::events::{Answer, AnswerStatus, Question, QuestionOption};
use crate::tool::tool_trait::{Tool, ToolCategory, ToolError, ToolExecutionResult, ToolSpec};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

pub const ASK_TOOL: &str = "ask";

/// Fewest and most options a question may offer.
pub const MIN_OPTIONS: usize = 2;
pub const MAX_OPTIONS: usize = 8;

/// Arguments of the `ask` tool.
#[derive(Debug, Clone, Deserialize)]
pub struct AskArgs {
    pub question: String,
    #[serde(default)]
    pub options: Vec<AskOption>,
    /// Defaults to true so the user can always provide a custom answer ("Other…").
    #[serde(default)]
    pub allow_free_text: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AskOption {
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
}

impl AskArgs {
    /// Validate the arguments and build the [`Question`] to show, tagged with `id`.
    /// The error text tells the model what to change.
    pub fn into_question(self, id: String) -> Result<Question, String> {
        let question = self.question.trim().to_string();
        if question.is_empty() {
            return Err("`question` must not be empty".to_string());
        }
        let n = self.options.len();
        if n != 0 && !(MIN_OPTIONS..=MAX_OPTIONS).contains(&n) {
            return Err(format!(
                "`options` needs {MIN_OPTIONS}-{MAX_OPTIONS} items (got {n}); omit it for a \
                 free-text question"
            ));
        }
        let mut options: Vec<QuestionOption> = Vec::with_capacity(n);
        for option in self.options {
            let label = option.label.trim().to_string();
            if label.is_empty() {
                return Err("every option needs a non-empty `label`".to_string());
            }
            if options.iter().any(|o| o.label.eq_ignore_ascii_case(&label)) {
                return Err(format!("duplicate option label `{label}`"));
            }
            let description = option
                .description
                .map(|d| d.trim().to_string())
                .filter(|d| !d.is_empty());
            options.push(QuestionOption { label, description });
        }
        let allow_free_text = self.allow_free_text.unwrap_or(true);
        if options.is_empty() && !allow_free_text {
            return Err(
                "a question without options needs `allow_free_text` (or give `options`)"
                    .to_string(),
            );
        }
        Ok(Question {
            id,
            question,
            options,
            allow_free_text,
        })
    }
}

/// What the model receives for a resolved question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskOutcome {
    /// JSON text of the tool result.
    pub output: String,
    /// The user dismissed the question; sets `ToolResult::cancelled`.
    pub cancelled: bool,
}

/// Turn an [`Answer`] into the tool result, checking it against the question: a chosen option
/// is resolved to its label, and text that is neither an option nor allowed free text is an
/// error the model can read.
pub fn outcome(question: &Question, answer: &Answer) -> Result<AskOutcome, String> {
    let (value, cancelled) = match answer.status {
        AnswerStatus::Cancelled => (
            json!({
                "status": "cancelled",
                "message": "The user dismissed the question without answering. Do not ask it \
                            again; continue on your best assumption, or stop and say what you \
                            need."
            }),
            true,
        ),
        AnswerStatus::Unavailable => (
            json!({
                "status": "unavailable",
                "message": "No user is available to answer. Proceed on your best assumption \
                            and state it in your reply."
            }),
            false,
        ),
        AnswerStatus::Answered => {
            let (text, free_text) = resolve(question, answer)?;
            (
                json!({"status": "answered", "answer": text, "free_text": free_text}),
                false,
            )
        }
    };
    Ok(AskOutcome {
        output: value.to_string(),
        cancelled,
    })
}

/// The resolved answer and whether it was typed rather than chosen.
pub(crate) fn resolve(question: &Question, answer: &Answer) -> Result<(String, bool), String> {
    let text = answer.answer.as_deref().map(str::trim).unwrap_or_default();
    if let Some(option) = answer.option.and_then(|i| question.options.get(i)) {
        return Ok((option.label.clone(), false));
    }
    if text.is_empty() {
        return Err("the answer was empty".to_string());
    }
    if let Some(option) = question
        .options
        .iter()
        .find(|o| o.label.eq_ignore_ascii_case(text))
    {
        return Ok((option.label.clone(), false));
    }
    if question.allow_free_text {
        return Ok((text.to_string(), true));
    }
    let labels: Vec<&str> = question.options.iter().map(|o| o.label.as_str()).collect();
    Err(format!(
        "the answer `{text}` is not one of the options ({}) and free text is not allowed",
        labels.join(", ")
    ))
}

/// Asks the user a question and waits for the answer.
#[derive(Debug, Default)]
pub struct AskTool;

impl AskTool {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for AskTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            ASK_TOOL,
            format!(
                "Ask the user when a request is ambiguous or has multiple valid product/design \
                 interpretations not answered by the codebase. Always use this tool instead of \
                 listing options in plain text, and ask before creating todos or editing files. \
                 Do not ask what other tools can find or ask for permission. Offer \
                 {MIN_OPTIONS}-{MAX_OPTIONS} `options` when choices are known (UI adds \"Other…\" \
                 by default), or omit `options` for an open question. Pauses until answered."
            ),
            json!({
                "type": "object",
                "properties": {
                    "question": {"type": "string", "description": "One clear question"},
                    "options": {
                        "type": "array",
                        "minItems": MIN_OPTIONS,
                        "maxItems": MAX_OPTIONS,
                        "items": {
                            "type": "object",
                            "properties": {
                                "label": {"type": "string", "description": "Short choice"},
                                "description": {"type": "string"}
                            },
                            "required": ["label"]
                        }
                    },
                    "allow_free_text": {
                        "type": "boolean",
                        "description": "Let the user type another answer via \"Other…\" \
                                        (default: true)"
                    }
                },
                "required": ["question"]
            }),
        )
        .with_category(ToolCategory::Read)
    }

    async fn execute(&self, _args: Value) -> Result<ToolExecutionResult, ToolError> {
        Err(ToolError::ExecutionFailed(format!(
            "{ASK_TOOL} is handled by the agent loop"
        )))
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(value: Value) -> AskArgs {
        serde_json::from_value(value).unwrap()
    }

    fn two_options() -> Value {
        json!([{"label": "SQLite", "description": "embedded"}, {"label": "Postgres"}])
    }

    #[test]
    fn free_text_is_enabled_by_default_and_can_be_disabled_with_options() {
        let open = args(json!({"question": " Name? "}))
            .into_question("q".into())
            .unwrap();
        assert!(open.allow_free_text && open.options.is_empty());
        assert_eq!(open.question, "Name?");

        let default_with_options = args(json!({"question": "DB?", "options": two_options()}))
            .into_question("q".into())
            .unwrap();
        assert!(default_with_options.allow_free_text);
        assert_eq!(
            default_with_options.options[0].description.as_deref(),
            Some("embedded")
        );

        let closed = args(json!({
            "question": "DB?",
            "options": two_options(),
            "allow_free_text": false
        }))
        .into_question("q".into())
        .unwrap();
        assert!(!closed.allow_free_text);
    }

    #[test]
    fn invalid_questions_say_what_to_change() {
        let err = |v: Value| args(v).into_question("q".into()).unwrap_err();
        assert!(err(json!({"question": "  "})).contains("must not be empty"));
        assert!(err(json!({"question": "x", "options": [{"label": "only"}]})).contains("2-8"));
        let nine: Vec<Value> = (0..9).map(|i| json!({"label": format!("o{i}")})).collect();
        assert!(err(json!({"question": "x", "options": nine})).contains("got 9"));
        assert!(
            err(json!({"question": "x", "options": [{"label": "A"}, {"label": "a"}]}))
                .contains("duplicate")
        );
        assert!(
            err(json!({"question": "x", "options": [{"label": " "}, {"label": "b"}]}))
                .contains("non-empty")
        );
        assert!(
            err(json!({"question": "x", "allow_free_text": false})).contains("allow_free_text")
        );
    }

    fn closed() -> Question {
        args(json!({"question": "DB?", "options": two_options(), "allow_free_text": false}))
            .into_question("q".into())
            .unwrap()
    }

    #[test]
    fn answers_resolve_to_labels_or_free_text() {
        let q = closed();
        let out = outcome(&q, &Answer::choice("q", 1, "ignored")).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&out.output).unwrap(),
            json!({"status": "answered", "answer": "Postgres", "free_text": false})
        );
        // Typed text that names an option is that option.
        let out = outcome(&q, &Answer::text("q", " sqlite ")).unwrap();
        assert!(out.output.contains("\"SQLite\"") && out.output.contains("\"free_text\":false"));

        let err = outcome(&q, &Answer::text("q", "MySQL")).unwrap_err();
        assert!(err.contains("not one of the options (SQLite, Postgres)"));

        let mut open = closed();
        open.allow_free_text = true;
        let out = outcome(&open, &Answer::text("q", "MySQL")).unwrap();
        assert!(out.output.contains("\"MySQL\"") && out.output.contains("\"free_text\":true"));
        assert!(outcome(&open, &Answer::text("q", "  ")).is_err());
    }

    #[test]
    fn cancelled_and_unavailable_are_structured_results() {
        let q = closed();
        let cancelled = outcome(&q, &Answer::cancelled("q")).unwrap();
        assert!(cancelled.cancelled && cancelled.output.contains("\"cancelled\""));
        let none = outcome(&q, &Answer::unavailable("q")).unwrap();
        assert!(!none.cancelled && none.output.contains("\"unavailable\""));
        assert!(none.output.contains("best assumption"));
    }
}
