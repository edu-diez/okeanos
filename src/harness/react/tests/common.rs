use super::super::*;
pub(super) use crate::context::cap::ContextCap;
pub(super) use crate::model::mock::MockModel;
pub(super) use crate::tool::tool_trait::{Tool, ToolError, ToolExecutionResult, ToolSpec};
pub(super) use async_trait::async_trait;
pub(super) use serde_json::{Value, json};
pub(super) use std::sync::Arc;
pub(super) use std::sync::atomic::{AtomicUsize, Ordering};
pub(super) use std::time::Duration;
pub(super) use tokio::sync::mpsc;

pub(super) struct TestTool {
    pub(super) name: &'static str,
    pub(super) delay_ms: u64,
    pub(super) fail: bool,
    pub(super) active: Arc<AtomicUsize>,
    pub(super) max_active: Arc<AtomicUsize>,
}

impl TestTool {
    pub(super) fn new(name: &'static str) -> Self {
        Self {
            name,
            delay_ms: 0,
            fail: false,
            active: Arc::new(AtomicUsize::new(0)),
            max_active: Arc::new(AtomicUsize::new(0)),
        }
    }
}

#[async_trait]
impl Tool for TestTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(self.name, "test tool", json!({"type": "object"}))
    }

    async fn execute(&self, _args: Value) -> Result<ToolExecutionResult, ToolError> {
        let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_active.fetch_max(now, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
        self.active.fetch_sub(1, Ordering::SeqCst);
        if self.fail {
            return Err(ToolError::ExecutionFailed("boom".into()));
        }
        Ok(ToolExecutionResult {
            output: format!("{} ok", self.name),
            exit_code: None,
            timed_out: false,
            cancelled: false,
            truncated: false,
            images: Vec::new(),
        })
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

pub(super) fn call(id: &str, name: &str) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: name.into(),
        args: json!({}),
        status: ToolCallStatus::Pending,
    }
}

pub(super) fn make_loop(model: MockModel, tools: ToolRegistry) -> ReactLoop<MockModel> {
    let capabilities = model.capabilities().clone();
    let conversation = Conversation::new("system".into(), ContextCap::new(100_000), capabilities);
    let (event_tx, _) = tokio::sync::broadcast::channel(1024);
    let retry = RetryPolicy {
        max_retries: 3,
        base_backoff_ms: 1,
        max_backoff_ms: 2,
    };
    ReactLoop::new(
        Arc::new(model),
        conversation,
        tools,
        ReactConfig::default(),
        event_tx,
    )
    .with_retry_policy(retry)
}

pub(super) async fn run_one(
    loop_: &mut ReactLoop<MockModel>,
    prompt: &str,
) -> Result<LoopDecision, ReactError> {
    let (_tx, rx) = mpsc::channel(1);
    loop_.run_turn(prompt.into(), rx).await
}

pub(super) fn tool_messages(loop_: &ReactLoop<MockModel>) -> Vec<String> {
    loop_
        .conversation()
        .messages()
        .iter()
        .filter(|m| m.role == MessageRole::Tool)
        .map(|m| m.content.clone())
        .collect()
}
