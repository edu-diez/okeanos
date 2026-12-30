//! Shared event types for TUI and headless/RPC parity.
//!
//! Per tui-design.md §7, every visible TUI state has a 1:1 JSON event.
//! These structs are serialized for headless/RPC and consumed by the TUI renderer.

use serde::{Deserialize, Serialize};

/// A message in the conversation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Message {
    pub role: MessageRole,
    pub content: String,
    pub tool_calls: Option<Vec<ToolCall>>,
    pub tool_call_id: Option<String>,
    pub ts: u64,
    /// Optional thinking/reasoning content (for frontier models with thinking capability).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    /// Reasoning blocks, images and error flag (omitted from logs when empty).
    #[serde(default, skip_serializing_if = "crate::model::MessageExtras::is_empty")]
    pub extras: crate::model::MessageExtras,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum MessageRole {
    User,
    Assistant,
    System,
    Tool,
}

impl std::fmt::Display for MessageRole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MessageRole::User => write!(f, "user"),
            MessageRole::Assistant => write!(f, "assistant"),
            MessageRole::System => write!(f, "system"),
            MessageRole::Tool => write!(f, "tool"),
        }
    }
}

/// A token delta from streaming model output.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Token {
    pub delta: String,
    pub ts: u64,
}

/// A tool call invocation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub args: serde_json::Value,
    pub status: ToolCallStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallStatus {
    Pending,
    Ok,
    Error,
}

/// A tool call result.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolResult {
    pub id: String,
    pub name: String,
    pub args: serde_json::Value,
    pub output: String,
    pub ok: bool,
    pub duration_ms: u64,
    pub truncated: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub cancelled: bool,
    /// Images from the tool, attached to the model message when the model has vision.
    #[serde(skip)]
    pub images: Vec<crate::model::ImagePart>,
}

/// A live output chunk from a running tool (ephemeral; not session-logged).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolOutput {
    /// Id of the tool call this chunk belongs to.
    pub id: String,
    pub name: String,
    /// Chunk sequence number within the call, starting at 0.
    pub seq: u64,
    pub chunk: String,
    pub ts: u64,
}

/// An approval request for a privileged operation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ApprovalRequest {
    pub id: String,
    pub tool: String,
    pub args: serde_json::Value,
    /// Preview of the file change for `edit`, `write` and `delete`; absent for other tools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<FileDiff>,
}

/// What a file tool call does to its target.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Create,
    Modify,
    Delete,
}

/// Side-effect-free preview of the change an `edit`, `write` or `delete` call would make.
///
/// Computed from the same preflight the tool runs, so it equals what executing produces.
/// A preflight failure sets `error` and leaves the diff empty.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FileDiff {
    pub path: String,
    pub change: ChangeKind,
    /// Added and removed line counts (exact even when `unified` is truncated).
    pub added: usize,
    pub removed: usize,
    /// Unified diff hunks (no file headers); empty on error or when there is nothing to show.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub unified: String,
    /// Context for the reader: no changes, binary content, directory size, truncation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Why the call cannot be applied (preflight failure).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The change a file tool call will make, tied to its tool call (ephemeral, not session-logged).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DiffEvent {
    /// Id of the tool call this diff belongs to.
    pub id: String,
    pub diff: FileDiff,
}

/// An approval decision.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Approval {
    pub id: String,
    pub decision: ApprovalDecision,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum ApprovalDecision {
    Allow,
    Deny,
    AllowAlways,
}

/// One choice offered with a [`Question`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QuestionOption {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// A question the model asks the user (`ask` tool). The loop pauses until the matching
/// [`Answer`] arrives; mirrors [`ApprovalRequest`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Question {
    pub id: String,
    pub question: String,
    /// Two to eight choices, or empty for a free-text question.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<QuestionOption>,
    /// Whether the user may type an answer instead of choosing an option.
    pub allow_free_text: bool,
}

/// How a question was resolved.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum AnswerStatus {
    #[default]
    Answered,
    /// The user dismissed the question (or the turn was interrupted while it was open).
    Cancelled,
    /// Nobody can answer (`--approval auto|deny`, a loop without an answer channel).
    Unavailable,
}

/// The resolution of a [`Question`]; mirrors [`Approval`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Answer {
    pub id: String,
    #[serde(default)]
    pub status: AnswerStatus,
    /// The chosen option's label or the typed text; absent unless `answered`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// 0-based index of the chosen option; absent for typed text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option: Option<usize>,
}

impl Answer {
    pub fn choice(id: impl Into<String>, index: usize, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            status: AnswerStatus::Answered,
            answer: Some(label.into()),
            option: Some(index),
        }
    }

    pub fn text(id: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            status: AnswerStatus::Answered,
            answer: Some(text.into()),
            option: None,
        }
    }

    pub fn cancelled(id: impl Into<String>) -> Self {
        Self::without_answer(id, AnswerStatus::Cancelled)
    }

    pub fn unavailable(id: impl Into<String>) -> Self {
        Self::without_answer(id, AnswerStatus::Unavailable)
    }

    fn without_answer(id: impl Into<String>, status: AnswerStatus) -> Self {
        Self {
            id: id.into(),
            status,
            answer: None,
            option: None,
        }
    }
}

/// A todo item.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Todo {
    pub id: String,
    pub title: String,
    pub done: bool,
}

/// Status bar information.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Status {
    pub model: String,
    /// Effective tier used by the current conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<crate::model::ModelTier>,
    /// Why the effective tier was selected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier_source: Option<ModelTierSource>,
    /// Active reasoning level; omitted when the provider uses its default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    pub provider_configured: bool,
    pub tokens_in: u64,
    /// Prompt tokens served from the provider cache.
    #[serde(default)]
    pub cache_read_tokens: u64,
    pub tokens_out: u64,
    /// Estimated tokens in the current request context, not cumulative session usage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<ContextUsage>,
    pub cost_usd: f64,
    pub elapsed_ms: u64,
    pub retries: u32,
    pub mode: String,
    /// MCP availability; absent when no MCP server is configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<McpSummary>,
}

/// Origin of the tier currently used by the session.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ModelTierSource {
    /// The model's tier was inferred from available model metadata.
    #[default]
    Classifier,
    /// A user tier override is active.
    Config,
    /// A previously learned per-model tier is active.
    LearnedProfile,
    /// The harness lowered the tier in this session after invalid tool calls.
    AdaptiveDowngrade,
    /// The session retained its current tier after switching models.
    Session,
}

impl std::fmt::Display for ModelTierSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let label = match self {
            Self::Classifier => "automatic classification",
            Self::Config => "configuration override",
            Self::LearnedProfile => "learned model profile",
            Self::AdaptiveDowngrade => "adaptive downgrade this session",
            Self::Session => "tier retained for this session",
        };
        f.write_str(label)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContextUsage {
    pub used_tokens: usize,
    pub cap_tokens: usize,
}

/// MCP server availability shown in the status bar.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpSummary {
    /// Enabled servers in the resolved config.
    pub servers: u32,
    /// Servers whose tools are available (connected or loaded from cache).
    pub active: u32,
    /// Tools discovered across all servers.
    pub tools: u32,
    /// Enabled server names and their available tool counts; never credentials or commands.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enabled_servers: Vec<McpServerInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpServerInfo {
    pub name: String,
    /// Tools available from a live connection or the discovery cache.
    pub tools: u32,
}

/// Git snapshot progress.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SnapshotProgress {
    pub phase: String,
    pub percent: f32,
    pub elapsed_ms: u64,
}

/// A log line.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Log {
    pub level: LogLevel,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

/// An error event.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ErrorEvent {
    pub code: String,
    pub message: String,
}

/// A turn interruption event (model generation cancelled by user).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Interrupted {
    /// Whether the interruption was user-initiated (Esc key) or signal-based (SIGINT).
    pub user_initiated: bool,
}

/// A thinking/reasoning channel event from the model.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Thinking {
    /// The thinking content (reasoning trace).
    pub content: String,
    /// Timestamp in milliseconds.
    pub ts: u64,
}

/// Sub-agent progress event (emitted periodically during sub-agent execution).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SubAgentProgress {
    /// Sub-agent ID.
    pub subagent_id: String,
    /// Current iteration number.
    pub iteration: usize,
    /// Brief status message.
    pub message: String,
    /// Timestamp in milliseconds.
    pub ts: u64,
}

/// Sub-agent completion event.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SubAgentComplete {
    /// Sub-agent ID.
    pub subagent_id: String,
    /// The todo ID that was delegated to this sub-agent.
    pub todo_id: String,
    /// Final result summary.
    pub summary: String,
    /// Tokens used by the sub-agent.
    pub tokens_used: u64,
    /// The final tool result from the sub-agent.
    pub result: ToolResult,
    /// Timestamp in milliseconds.
    pub ts: u64,
}

/// Sub-agent error event.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SubAgentError {
    /// Sub-agent ID.
    pub subagent_id: String,
    /// Error code.
    pub code: String,
    /// Error message.
    pub message: String,
    /// Timestamp in milliseconds.
    pub ts: u64,
}

/// One model request attempt: timing, token usage and outcome.
///
/// Logged for every attempt (including failed/retried ones) so cost, cache hit
/// rate and latency can be recomputed from a session log alone.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModelCall {
    /// ReAct iteration within the current turn.
    pub iteration: usize,
    /// Retry attempt for this iteration (0 = first try).
    pub attempt: usize,
    pub model: String,
    /// Time from request start to the first streamed output, if any arrived.
    pub ttft_ms: Option<u64>,
    /// Time from request start to end of stream (or failure).
    pub total_ms: u64,
    /// Provider-reported usage, or an estimate when `usage_estimated`.
    pub usage: Option<crate::model::Usage>,
    #[serde(default)]
    pub usage_estimated: bool,
    /// Cost of this call; only known when cost tracking is enabled.
    pub cost_usd: Option<f64>,
    /// `end_turn`, `tool_use` or `length`.
    pub stop_reason: Option<String>,
    /// Failure message when the attempt did not complete.
    pub error: Option<String>,
    /// Whether the harness retried after this failure.
    #[serde(default)]
    pub retried: bool,
    /// Provider-error retries allowed per call, set when `retried` after a provider error
    /// (not after a context-overflow compaction).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_limit: Option<usize>,
    pub ts: u64,
}

/// How full the context is, once it nears the cap.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum ContextWarningLevel {
    /// At or above the warning threshold (85% by default).
    Warning,
    /// At or above the critical threshold (95%), or the hard cap.
    Critical,
}

/// The conversation crossed a context threshold (emitted once per level, not every iteration).
///
/// Token counts are estimates.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ContextWarning {
    pub level: ContextWarningLevel,
    pub used_tokens: usize,
    pub max_tokens: usize,
    pub ts: u64,
}

/// Reproducibility metadata, logged once when a loop starts its first turn.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RunMeta {
    pub okeanos_version: String,
    pub model: String,
    pub tier: String,
    /// SHA-256 of the system prompt (first message sent to the model).
    pub system_prompt_sha256: String,
    /// SHA-256 of the serialized tool specs.
    pub tools_sha256: String,
    pub tool_count: usize,
    pub permission_mode: String,
    pub temperature: Option<f64>,
    pub max_tokens: Option<usize>,
    pub reasoning: Option<String>,
    pub ts: u64,
}

/// Context compaction event.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CompactionEvent {
    /// The trigger that initiated compaction.
    pub trigger: CompactionTrigger,
    /// The compaction strategy used.
    pub strategy: CompactionStrategy,
    /// Tokens before compaction.
    pub tokens_before: usize,
    /// Tokens after compaction.
    pub tokens_after: usize,
    /// Number of messages removed.
    pub messages_removed: usize,
    /// Number of turns summarized.
    pub turns_summarized: usize,
    /// Whether native provider compaction was used.
    pub native_provider: Option<String>,
    /// Human-readable summary of what was compacted.
    pub summary: String,
    /// Timestamp in milliseconds.
    pub ts: u64,
}

/// Trigger that initiated compaction.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum CompactionTrigger {
    /// Automatic compaction at threshold.
    Auto,
    /// Manual compaction via /compact command.
    Manual,
    /// Compaction due to provider context overflow.
    OverflowRecovery,
    /// Compaction after model switch to smaller context.
    ModelDownshift,
}

/// Compaction strategy used.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum CompactionStrategy {
    /// Deterministic truncation with dropped-work summaries.
    Basic,
    /// LLM-based summarization.
    Agentic,
    /// Native provider compaction (OpenAI Responses, Anthropic).
    Native,
    /// Old tool outputs cleared; nothing was summarized.
    Prune,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ConfigModalAction {
    Open,
    Step,
    Close,
}

/// Payload for `config_modal` events.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ConfigModalEvent {
    pub action: ConfigModalAction,
    pub step: Option<u8>,
    pub data: Option<serde_json::Value>,
}

/// Payload for `config_saved` event.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ConfigSaved {
    pub path: String,
    pub provider_kind: String,
    pub model: String,
    pub base_url: String,
}

/// Union of all event types for the event stream.
///
/// The JSON `type` is the snake_case variant name (`approval_request`, `tool_call`, …; the
/// sub-agent events are `subagent_*`). Before 0.33.0 it was the PascalCase variant name, so
/// each variant also accepts that spelling when reading, which keeps old session logs
/// resumable; new output always uses snake_case.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    #[serde(alias = "Message")]
    Message(Message),
    #[serde(alias = "Token")]
    Token(Token),
    #[serde(alias = "ToolCall")]
    ToolCall(ToolCall),
    #[serde(alias = "ToolResult")]
    ToolResult(ToolResult),
    #[serde(alias = "ToolOutput")]
    ToolOutput(ToolOutput),
    #[serde(alias = "Diff")]
    Diff(DiffEvent),
    #[serde(alias = "ApprovalRequest")]
    ApprovalRequest(ApprovalRequest),
    #[serde(alias = "Approval")]
    Approval(Approval),
    #[serde(alias = "Question")]
    Question(Question),
    #[serde(alias = "Answer")]
    Answer(Answer),
    #[serde(alias = "Todo")]
    Todo(Todo),
    #[serde(alias = "Status")]
    Status(Status),
    #[serde(alias = "SnapshotProgress")]
    SnapshotProgress(SnapshotProgress),
    #[serde(alias = "Log")]
    Log(Log),
    #[serde(alias = "Error")]
    Error(ErrorEvent),
    #[serde(alias = "ConfigModal")]
    ConfigModal(ConfigModalEvent),
    #[serde(alias = "ConfigSaved")]
    ConfigSaved(ConfigSaved),
    #[serde(alias = "Interrupted")]
    Interrupted(Interrupted),
    #[serde(alias = "Thinking")]
    Thinking(Thinking),
    #[serde(alias = "Compaction")]
    Compaction(CompactionEvent),
    #[serde(alias = "ContextWarning")]
    ContextWarning(ContextWarning),
    #[serde(alias = "ModelCall")]
    ModelCall(ModelCall),
    #[serde(alias = "RunMeta")]
    RunMeta(RunMeta),
    #[serde(rename = "subagent_progress", alias = "SubAgentProgress")]
    SubAgentProgress(SubAgentProgress),
    #[serde(rename = "subagent_complete", alias = "SubAgentComplete")]
    SubAgentComplete(SubAgentComplete),
    #[serde(rename = "subagent_error", alias = "SubAgentError")]
    SubAgentError(SubAgentError),
    #[serde(rename = "subagent_event", alias = "SubAgentEvent")]
    SubAgentEvent(SubAgentEvent),
}

/// A child transcript event, kept separate from the parent's conversation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SubAgentEvent {
    pub subagent_id: String,
    pub event: Box<Event>,
}

impl Event {
    pub fn message(msg: Message) -> Self {
        Event::Message(msg)
    }

    pub fn token(delta: String, ts: u64) -> Self {
        Event::Token(Token { delta, ts })
    }

    pub fn tool_call(call: ToolCall) -> Self {
        Event::ToolCall(call)
    }

    pub fn tool_result(result: ToolResult) -> Self {
        Event::ToolResult(result)
    }

    pub fn tool_output(output: ToolOutput) -> Self {
        Event::ToolOutput(output)
    }

    pub fn diff(id: String, diff: FileDiff) -> Self {
        Event::Diff(DiffEvent { id, diff })
    }

    pub fn approval_request(req: ApprovalRequest) -> Self {
        Event::ApprovalRequest(req)
    }

    pub fn approval(approval: Approval) -> Self {
        Event::Approval(approval)
    }

    pub fn question(question: Question) -> Self {
        Event::Question(question)
    }

    pub fn answer(answer: Answer) -> Self {
        Event::Answer(answer)
    }

    pub fn todo(todo: Todo) -> Self {
        Event::Todo(todo)
    }

    pub fn status(status: Status) -> Self {
        Event::Status(status)
    }

    pub fn snapshot_progress(progress: SnapshotProgress) -> Self {
        Event::SnapshotProgress(progress)
    }

    pub fn log(level: LogLevel, message: String) -> Self {
        Event::Log(Log { level, message })
    }

    pub fn error(code: String, message: String) -> Self {
        Event::Error(ErrorEvent { code, message })
    }

    pub fn config_modal(
        action: ConfigModalAction,
        step: Option<u8>,
        data: Option<serde_json::Value>,
    ) -> Self {
        Event::ConfigModal(ConfigModalEvent { action, step, data })
    }

    pub fn config_saved(
        path: String,
        provider_kind: String,
        model: String,
        base_url: String,
    ) -> Self {
        Event::ConfigSaved(ConfigSaved {
            path,
            provider_kind,
            model,
            base_url,
        })
    }

    pub fn interrupted(user_initiated: bool) -> Self {
        Event::Interrupted(Interrupted { user_initiated })
    }

    pub fn thinking(content: String, ts: u64) -> Self {
        Event::Thinking(Thinking { content, ts })
    }

    pub fn compaction(event: CompactionEvent) -> Self {
        Event::Compaction(event)
    }

    pub fn context_warning(event: ContextWarning) -> Self {
        Event::ContextWarning(event)
    }

    pub fn subagent_progress(event: SubAgentProgress) -> Self {
        Event::SubAgentProgress(event)
    }

    pub fn subagent_complete(event: SubAgentComplete) -> Self {
        Event::SubAgentComplete(event)
    }

    pub fn subagent_error(event: SubAgentError) -> Self {
        Event::SubAgentError(event)
    }
}

/// Broadcast channel for events (TUI + headless share the same stream).
pub type EventSender = tokio::sync::broadcast::Sender<Event>;
pub type EventReceiver = tokio::sync::broadcast::Receiver<Event>;

/// Create a new event broadcast channel with a reasonable buffer.
pub fn event_channel() -> (EventSender, EventReceiver) {
    tokio::sync::broadcast::channel(4096)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_request_json_carries_the_diff_only_when_present() {
        let plain = ApprovalRequest {
            id: "a".into(),
            tool: "run".into(),
            args: serde_json::json!({}),
            diff: None,
        };
        let json = serde_json::to_value(Event::ApprovalRequest(plain)).unwrap();
        assert!(json.get("diff").is_none());

        let with_diff = ApprovalRequest {
            id: "a".into(),
            tool: "edit".into(),
            args: serde_json::json!({}),
            diff: Some(FileDiff {
                path: "src/a.rs".into(),
                change: ChangeKind::Modify,
                added: 1,
                removed: 1,
                unified: "@@ -1 +1 @@\n-a\n+b\n".into(),
                note: None,
                error: None,
            }),
        };
        let json = serde_json::to_value(Event::ApprovalRequest(with_diff.clone())).unwrap();
        assert_eq!(json["diff"]["change"], "modify");
        assert_eq!(json["diff"]["added"], 1);
        assert!(json["diff"].get("error").is_none());
        let back: Event = serde_json::from_value(json).unwrap();
        assert_eq!(back, Event::ApprovalRequest(with_diff));
    }

    #[test]
    fn question_and_answer_json_omit_empty_fields_and_default_the_status() {
        let q = Question {
            id: "q-1".into(),
            question: "Which database?".into(),
            options: vec![
                QuestionOption {
                    label: "SQLite".into(),
                    description: Some("embedded".into()),
                },
                QuestionOption {
                    label: "Postgres".into(),
                    description: None,
                },
            ],
            allow_free_text: false,
        };
        let json = serde_json::to_value(Event::Question(q.clone())).unwrap();
        assert_eq!(json["type"], "question");
        assert_eq!(json["options"][0]["description"], "embedded");
        assert!(json["options"][1].get("description").is_none());
        assert_eq!(
            serde_json::from_value::<Event>(json).unwrap(),
            Event::Question(q)
        );

        let free = serde_json::to_value(Event::Question(Question {
            id: "q-2".into(),
            question: "Name?".into(),
            options: vec![],
            allow_free_text: true,
        }))
        .unwrap();
        assert!(free.get("options").is_none());

        // Only `id` and `answer` are needed from a client; the status defaults to answered.
        let a: Answer = serde_json::from_str(r#"{"id":"q-1","answer":"SQLite"}"#).unwrap();
        assert_eq!(a.status, AnswerStatus::Answered);
        let json = serde_json::to_value(Event::Answer(Answer::cancelled("q-1"))).unwrap();
        assert_eq!(json["status"], "cancelled");
        assert!(json.get("answer").is_none());
    }

    #[test]
    fn event_types_are_snake_case_and_the_old_spelling_still_parses() {
        let new = |event: Event| serde_json::to_value(event).unwrap()["type"].clone();
        assert_eq!(new(Event::log(LogLevel::Info, "x".into())), "log");
        assert_eq!(
            new(Event::approval_request(ApprovalRequest {
                id: "a".into(),
                tool: "run".into(),
                args: serde_json::json!({}),
                diff: None,
            })),
            "approval_request"
        );
        assert_eq!(
            new(Event::subagent_error(SubAgentError {
                subagent_id: "s".into(),
                code: "c".into(),
                message: "m".into(),
                ts: 1,
            })),
            "subagent_error"
        );
        assert_eq!(
            new(Event::context_warning(ContextWarning {
                level: ContextWarningLevel::Warning,
                used_tokens: 1,
                max_tokens: 2,
                ts: 3,
            })),
            "context_warning"
        );

        // Session logs written before 0.33.0 used the PascalCase variant names.
        let old = r#"{"type":"SubAgentError","subagent_id":"s","code":"c","message":"m","ts":1}"#;
        assert!(matches!(
            serde_json::from_str::<Event>(old),
            Ok(Event::SubAgentError(_))
        ));
        let old = r#"{"type":"ApprovalRequest","id":"a","tool":"run","args":{}}"#;
        assert!(matches!(
            serde_json::from_str::<Event>(old),
            Ok(Event::ApprovalRequest(_))
        ));
        let current = r#"{"type":"approval_request","id":"a","tool":"run","args":{}}"#;
        assert!(matches!(
            serde_json::from_str::<Event>(current),
            Ok(Event::ApprovalRequest(_))
        ));
    }

    #[test]
    fn approval_requests_without_a_diff_field_still_parse() {
        let old = r#"{"type":"approval_request","id":"a","tool":"run","args":{}}"#;
        let Event::ApprovalRequest(req) = serde_json::from_str(old).unwrap() else {
            panic!("approval request expected");
        };
        assert!(req.diff.is_none());
    }

    #[test]
    fn steered_messages_carry_a_marker_that_old_logs_lack() {
        let steered = Message {
            role: MessageRole::User,
            content: "use sqlite".into(),
            tool_calls: None,
            tool_call_id: None,
            ts: 1,
            thinking: None,
            extras: crate::model::MessageExtras {
                steered: true,
                ..Default::default()
            },
        };
        let json = serde_json::to_value(Event::Message(steered.clone())).unwrap();
        assert_eq!(json["type"], "message");
        assert_eq!(json["extras"]["steered"], true);
        assert_eq!(
            serde_json::from_value::<Event>(json).unwrap(),
            Event::Message(steered)
        );

        let plain = r#"{"type":"message","role":"user","content":"go","tool_calls":null,"tool_call_id":null,"ts":1}"#;
        let Event::Message(m) = serde_json::from_str(plain).unwrap() else {
            panic!("message expected");
        };
        assert!(!m.extras.steered);
        let json = serde_json::to_value(Event::Message(m)).unwrap();
        assert!(
            json.get("extras").is_none(),
            "unmarked messages are unchanged"
        );
    }
}
