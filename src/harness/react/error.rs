use super::*;
use thiserror::Error;

/// Errors from the ReAct loop.
#[derive(Debug, Error)]
pub enum ReactError {
    #[error("model error: {0}")]
    Model(#[from] ModelError),
    #[error("conversation error: {0}")]
    Conversation(#[from] ConversationError),
    #[error("tool error: {0}")]
    Tool(String),
    #[error("context cap exceeded: {0}")]
    ContextCap(#[from] crate::context::cap::ContextCapError),
    #[error("cost budget: {0}")]
    CostBudget(#[from] CostBudgetError),
    #[error("selective context error: {0}")]
    SelectiveContext(#[from] crate::context::selective::SelectiveContextError),
    #[error("max iterations ({max_iter}) reached")]
    MaxIterations { max_iter: usize },
    #[error("max elapsed time ({max_elapsed_sec}s) reached")]
    MaxElapsed { max_elapsed_sec: u64 },
    #[error("interrupted by signal")]
    Interrupted,
    #[error("approval required for {tool}")]
    ApprovalRequired { tool: String },
    #[error("loop stopped: {reason}")]
    Stopped { reason: String },
    #[error("unexpected error: {0}")]
    Other(#[from] anyhow::Error),
}

impl ReactError {
    /// Stable machine-readable code for the `error` event.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Model(_) => "model_error",
            Self::Conversation(ConversationError::ContextCap(_)) | Self::ContextCap(_) => {
                "context_cap_exceeded"
            }
            Self::Conversation(_) => "conversation_error",
            Self::Tool(_) => "tool_error",
            Self::CostBudget(_) => "cost_budget",
            Self::SelectiveContext(_) => "selective_context_error",
            Self::MaxIterations { .. } => "max_iterations",
            Self::MaxElapsed { .. } => "max_elapsed",
            Self::Interrupted => "interrupted",
            Self::ApprovalRequired { .. } => "approval_required",
            Self::Stopped { .. } => "stopped",
            Self::Other(_) => "internal_error",
        }
    }

    /// Message for the `error` event: the error text, with a next step for context-cap errors.
    pub fn report_message(&self) -> String {
        let cap = match self {
            Self::Conversation(ConversationError::ContextCap(e)) | Self::ContextCap(e) => e,
            _ => return self.to_string(),
        };
        format!(
            "estimated {} tokens > cap {} tokens (estimates). Run /compact, start a new session \
             or raise [context] cap.",
            cap.estimated, cap.cap
        )
    }
}
