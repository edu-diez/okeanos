use super::super::*;
use super::common::*;

#[tokio::test]
async fn startup_status_has_model_context_and_mcp_details_without_a_user_prompt() {
    let mut tools = ToolRegistry::new();
    tools.register(TestTool::new("inspect"));
    let mut loop_ = make_loop(MockModel::frontier("initial-model"), tools).with_mcp_summary(Some(
        crate::events::McpSummary {
            servers: 1,
            active: 1,
            tools: 2,
            enabled_servers: vec![crate::events::McpServerInfo {
                name: "docs".into(),
                tools: 2,
            }],
        },
    ));
    let mut events = loop_.event_tx().subscribe();
    loop_.emit_status().await;
    let Event::Status(status) = events.try_recv().unwrap() else {
        panic!("initial event must expose status before any prompt");
    };
    assert_eq!(status.model, "initial-model");
    assert_eq!(status.tier, Some(crate::model::ModelTier::Frontier));
    assert_eq!(
        status.tier_source,
        Some(crate::events::ModelTierSource::Classifier)
    );
    assert!(loop_.conversation.messages().is_empty());
    let context = status.context.unwrap();
    assert_eq!(context.cap_tokens, 100_000);
    assert_eq!(context.used_tokens, loop_.context_breakdown().total_tokens);
    assert!(loop_.context_breakdown().tool_schemas.tokens > 0);
    assert_eq!(status.mcp.as_ref().unwrap().enabled_servers[0].name, "docs");
    assert_eq!(
        serde_json::from_value::<crate::events::Status>(json!(status)).unwrap(),
        status
    );

    loop_.set_model(Arc::new(MockModel::frontier("new-model")));
    let Event::Status(status) = events.try_recv().unwrap() else {
        panic!("a model switch must refresh status even without a prompt");
    };
    assert_eq!(status.model, "new-model");
    assert_eq!(status.tier, Some(crate::model::ModelTier::Frontier));
    assert_eq!(
        status.tier_source,
        Some(crate::events::ModelTierSource::Session)
    );
}

#[tokio::test]
async fn context_status_drops_after_compaction_without_resetting_usage_totals() {
    let model = MockModel::frontier("m");
    model.push_response(MockModel::text_response("## Goal\nKeep the current task."));
    let mut loop_ = make_loop(model, ToolRegistry::new()).with_compaction(
        crate::context::compaction::CompactionConfig {
            preserve_recent_tokens: 100,
            ..Default::default()
        },
    );
    for i in 0..6 {
        loop_
            .conversation
            .add_user_message(format!("request {i} {}", "history ".repeat(100)))
            .unwrap();
        loop_
            .conversation
            .add_assistant_message("previous answer".into(), None, None)
            .unwrap();
    }
    loop_.tokens_in_total = 10_000_000;
    let before = loop_.status_snapshot();
    let mut events = loop_.event_tx().subscribe();
    assert!(loop_.compact_context().await.unwrap().is_some());
    let status = std::iter::from_fn(|| events.try_recv().ok())
        .find_map(|e| match e {
            Event::Status(status) => Some(status),
            _ => None,
        })
        .expect("compaction publishes the reduced context immediately");
    assert!(status.context.unwrap().used_tokens < before.context.unwrap().used_tokens);
    assert_eq!(
        status.context.unwrap().used_tokens,
        loop_.context_breakdown().total_tokens
    );
    assert_eq!(status.tokens_in, 10_000_000);
}

struct StreamingTool;

#[async_trait]
impl Tool for StreamingTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("stream", "streams", json!({"type": "object"}))
    }

    async fn execute(&self, _args: Value) -> Result<ToolExecutionResult, ToolError> {
        Ok(ToolExecutionResult::output("final"))
    }

    async fn execute_streaming(
        &self,
        _args: Value,
        output: crate::tool::tool_trait::ToolOutputSink,
    ) -> Result<ToolExecutionResult, ToolError> {
        output.send("one\n");
        tokio::task::yield_now().await;
        output.send("two\n");
        Ok(ToolExecutionResult::output("final"))
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[tokio::test]
async fn streamed_tool_output_is_emitted_before_the_result() {
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::tool_call_response("", vec![call("1", "stream")]),
        MockModel::text_response("done"),
    ]);
    let mut tools = ToolRegistry::new();
    tools.register(StreamingTool);
    let mut loop_ = make_loop(model, tools);
    let mut events = loop_.event_tx().subscribe();

    run_one(&mut loop_, "go").await.unwrap();

    let mut chunks = Vec::new();
    let mut result_seen = false;
    while let Ok(event) = events.try_recv() {
        match event {
            Event::ToolOutput(out) => {
                assert!(!result_seen, "tool_output after tool_result");
                assert_eq!(out.id, "1");
                assert_eq!(out.seq as usize, chunks.len());
                chunks.push(out.chunk);
            }
            Event::ToolResult(_) => result_seen = true,
            _ => {}
        }
    }
    assert_eq!(chunks, vec!["one\n".to_string(), "two\n".to_string()]);
    assert!(result_seen);
    assert_eq!(tool_messages(&loop_), vec!["final".to_string()]);
}

#[tokio::test]
async fn approval_request_carries_the_diff_and_the_allowed_call_emits_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, "one\ntwo\n").unwrap();
    let edit = ToolCall {
        id: "e1".into(),
        name: "edit".into(),
        args: json!({
            "path": path.to_string_lossy(),
            "format": "str_replace",
            "old_str": "two",
            "new_str": "2"
        }),
        status: ToolCallStatus::Pending,
    };
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::tool_call_response("", vec![edit]),
        MockModel::text_response("done"),
    ]);
    let mut tools = ToolRegistry::new();
    tools.register(crate::tool::builtin::EditTool::new());
    let (approval_tx, approval_rx) = mpsc::channel(4);
    let mut loop_ = make_loop(model, tools).with_approval_receiver(approval_rx);
    let mut events = loop_.event_tx().subscribe();

    let responder = tokio::spawn(async move {
        let (mut request, mut diff_event) = (None, None);
        while let Ok(event) = events.recv().await {
            match event {
                Event::ApprovalRequest(req) => {
                    approval_tx
                        .send(Approval {
                            id: req.id.clone(),
                            decision: ApprovalDecision::Allow,
                        })
                        .await
                        .unwrap();
                    request = Some(req);
                }
                Event::Diff(d) => diff_event = Some(d),
                Event::ToolResult(_) => break,
                _ => {}
            }
        }
        (request.unwrap(), diff_event.unwrap())
    });
    run_one(&mut loop_, "go").await.unwrap();
    let (request, diff_event) = responder.await.unwrap();

    let diff = request.diff.expect("approval request carries the diff");
    assert_eq!((diff.added, diff.removed), (1, 1));
    assert!(diff.unified.contains("-two\n+2\n"));
    assert_eq!(diff_event.id, "e1");
    assert_eq!(diff_event.diff, diff);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\n2\n");
}

#[tokio::test]
async fn a_failing_edit_is_previewed_as_an_error_in_the_approval_request() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, "one\n").unwrap();
    let edit = ToolCall {
        id: "e1".into(),
        name: "edit".into(),
        args: json!({
            "path": path.to_string_lossy(),
            "format": "str_replace",
            "old_str": "absent",
            "new_str": "x"
        }),
        status: ToolCallStatus::Pending,
    };
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::tool_call_response("", vec![edit]),
        MockModel::text_response("done"),
    ]);
    let mut tools = ToolRegistry::new();
    tools.register(crate::tool::builtin::EditTool::new());
    let (approval_tx, approval_rx) = mpsc::channel(4);
    let mut loop_ = make_loop(model, tools).with_approval_receiver(approval_rx);
    let mut events = loop_.event_tx().subscribe();

    let responder = tokio::spawn(async move {
        while let Ok(event) = events.recv().await {
            if let Event::ApprovalRequest(req) = event {
                approval_tx
                    .send(Approval {
                        id: req.id.clone(),
                        decision: ApprovalDecision::Deny,
                    })
                    .await
                    .unwrap();
                return req;
            }
        }
        panic!("no approval request");
    });
    run_one(&mut loop_, "go").await.unwrap();

    let diff = responder.await.unwrap().diff.unwrap();
    assert!(diff.error.is_some_and(|e| e.contains("old_str")));
    assert!(diff.unified.is_empty());
}
