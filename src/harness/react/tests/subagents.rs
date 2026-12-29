use super::super::*;
use super::common::*;
use crate::config::{AgentProfile, AgentRegistry, WorkspaceMode};
use crate::events::SubAgentEvent;

struct GatedRead(Arc<tokio::sync::Semaphore>);

#[async_trait]
impl Tool for GatedRead {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("inspect", "test read", json!({"type": "object"}))
    }

    async fn execute(&self, _args: Value) -> Result<ToolExecutionResult, ToolError> {
        self.0.acquire().await.unwrap().forget();
        Ok(ToolExecutionResult::output("inspected"))
    }

    async fn execute_streaming(
        &self,
        args: Value,
        output: crate::tool::tool_trait::ToolOutputSink,
    ) -> Result<ToolExecutionResult, ToolError> {
        output.send("child live output");
        self.execute(args).await
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

fn profile(name: &str) -> AgentProfile {
    AgentProfile {
        name: name.into(),
        description: "test child".into(),
        model: format!("child-{name}"),
        tools: vec!["inspect".into()],
        disallowed_tools: Vec::new(),
        max_depth: 1,
        token_budget: 40_000,
        workspace_mode: WorkspaceMode::Inherit,
        instructions: String::new(),
        max_turns: Some(5),
    }
}

fn delegate(id: &str, agent: &str, background: bool) -> ToolCall {
    ToolCall {
        args: json!({"agent": agent, "prompt": "inspect", "background": background}),
        ..call(id, "agent")
    }
}

async fn background_completion_is_withheld(native: bool, interactive: bool) {
    let dir = tempfile::tempdir().unwrap();
    let mut model = if native {
        MockModel::frontier("parent")
    } else {
        MockModel::small("parent")
    };
    model.set_streaming(true);
    let delegates = vec![delegate("a", "one", true), delegate("b", "two", true)];
    let delegation = if native {
        MockModel::tool_call_response("Delegating.", delegates)
    } else {
        MockModel::text_response(
            "<tool_call name=\"agent\">{\"agent\":\"one\",\"prompt\":\"inspect\",\"background\":true}</tool_call>\n\
             <tool_call name=\"agent\">{\"agent\":\"two\",\"prompt\":\"inspect\",\"background\":true}</tool_call>",
        )
    };
    let mut premature = MockModel::text_response("PREMATURE ANSWER");
    premature.thinking = Some("premature thinking".into());
    model.push_responses(vec![
        delegation,
        if native {
            MockModel::tool_call_response(
                "Continuing parent research.",
                vec![call("p", "parent_read")],
            )
        } else {
            MockModel::text_response("<tool_call name=\"parent_read\">{}</tool_call>")
        },
        premature,
        MockModel::text_response("Synthesized answer."),
    ]);

    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut tools = ToolRegistry::new();
    tools.register(GatedRead(gate.clone()));
    tools.register(TestTool::new("parent_read"));
    tools.register(crate::tool::agent::AgentTool::new(
        "one, two".into(),
        vec!["one".into(), "two".into()],
    ));
    let mut registry = AgentRegistry::new();
    let mut children = std::collections::HashMap::new();
    for name in ["one", "two"] {
        registry.insert(profile(name));
        let mut child = MockModel::frontier(format!("child-{name}"));
        child.set_streaming(true);
        let mut first = MockModel::tool_call_response(
            format!("{name} child commentary"),
            vec![call("inspect", "inspect")],
        );
        first.thinking = Some(format!("{name} child thinking"));
        if name == "one" {
            child.push_response(MockModel::rate_limit_error(0));
        }
        child.push_responses(vec![
            first,
            MockModel::text_response(format!("{name} child report")),
        ]);
        children.insert(format!("child-{name}"), Arc::new(child) as Arc<dyn Model>);
    }
    let resolver = Arc::new(move |name: &str| children.get(name).cloned());
    let mut manager = SessionManager::with_storage_root(dir.path().join("sessions"), None).unwrap();
    let session_id = manager.start_session(dir.path(), dir.path()).unwrap();
    let session = Arc::new(Mutex::new(manager));
    let mut loop_ = make_loop(model, tools)
        .with_project_root(dir.path().to_path_buf())
        .with_agent_registry(Arc::new(registry))
        .with_model_resolver(resolver)
        .with_session_arc(session.clone());
    let mut events = loop_.event_tx().subscribe();
    let mut watcher = loop_.event_tx().subscribe();
    let releaser = tokio::spawn(async move {
        while let Ok(event) = watcher.recv().await {
            if matches!(event, Event::ModelCall(ref call) if call.iteration == 2 && !call.retried) {
                gate.add_permits(2);
                return;
            }
        }
        panic!("no parent completion candidate");
    });

    let (_shutdown_tx, shutdown_rx) = mpsc::channel(1);
    let answer = if interactive {
        match loop_.run_turn("go".into(), shutdown_rx).await.unwrap() {
            LoopDecision::Complete(answer) => answer,
            other => panic!("unexpected decision: {other:?}"),
        }
    } else {
        loop_.run("go".into()).await.unwrap()
    };
    releaser.await.unwrap();
    assert_eq!(answer, "Synthesized answer.");
    assert!(tool_messages(&loop_).iter().any(|m| m == "parent_read ok"));

    let seen: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    let mut complete_count = 0;
    let mut child_ids = std::collections::HashSet::new();
    let mut child_kinds = std::collections::HashSet::new();
    for event in &seen {
        match event {
            Event::SubAgentComplete(_) => complete_count += 1,
            Event::Message(message) => {
                assert!(!message.content.contains("child"), "{message:?}");
                assert!(!message.content.contains("PREMATURE"));
                assert_ne!(message.thinking.as_deref(), Some("premature thinking"));
                if message.content == "Synthesized answer." {
                    assert_eq!(complete_count, 2);
                }
            }
            Event::Token(token) => {
                assert!(!token.delta.contains("PREMATURE"));
                assert!(!token.delta.contains("child"));
            }
            Event::Thinking(thinking) => {
                assert!(!thinking.content.contains("premature"));
                assert!(!thinking.content.contains("child"));
            }
            Event::Status(status) => assert_eq!(status.model, "parent"),
            Event::ModelCall(call) => assert_eq!(call.model, "parent"),
            Event::SubAgentEvent(child) => {
                child_ids.insert(&child.subagent_id);
                child_kinds.insert(match child.event.as_ref() {
                    Event::Message(_) => "message",
                    Event::Token(_) => "token",
                    Event::Thinking(_) => "thinking",
                    Event::ToolCall(_) => "tool_call",
                    Event::ToolResult(_) => "tool_result",
                    Event::ToolOutput(_) => "tool_output",
                    Event::Status(_) => "status",
                    _ => "other",
                });
            }
            _ => {}
        }
    }
    assert_eq!(complete_count, 2);
    assert_eq!(child_ids.len(), 2);
    for kind in [
        "message",
        "token",
        "thinking",
        "tool_call",
        "tool_result",
        "tool_output",
        "status",
    ] {
        assert!(child_kinds.contains(kind), "missing scoped {kind}");
    }
    let (_, saved, _) = session.lock().unwrap().load_session(&session_id).unwrap();
    let (restored, _) = crate::session::resume::replay_events(&saved);
    assert!(restored.iter().all(|m| !m.content.contains("child")));
    assert!(restored.iter().all(|m| !m.content.contains("PREMATURE")));
    assert!(saved.iter().any(|e| matches!(
        e,
        Event::SubAgentEvent(child) if matches!(child.event.as_ref(), Event::Message(_))
    )));
    assert!(saved.iter().all(|e| !matches!(
        e,
        Event::SubAgentEvent(child)
            if matches!(child.event.as_ref(), Event::Token(_) | Event::Thinking(_) | Event::ToolOutput(_))
    )));
    let conversation = loop_.conversation().messages();
    assert_eq!(
        conversation
            .iter()
            .filter(|m| m.content.contains("child report"))
            .count(),
        1,
        "both reports are delivered together"
    );
}

#[tokio::test]
async fn subagents_are_isolated_and_background_reports_precede_the_tui_answer() {
    background_completion_is_withheld(true, true).await;
}

#[tokio::test]
async fn subagents_are_isolated_and_background_reports_precede_the_headless_answer() {
    background_completion_is_withheld(true, false).await;
}

#[tokio::test]
async fn subagents_are_isolated_and_text_tool_reports_precede_the_answer() {
    background_completion_is_withheld(false, true).await;
}

#[tokio::test]
async fn child_questions_still_bubble_up_and_accept_answers() {
    let model = MockModel::frontier("child");
    model.push_responses(vec![
        MockModel::tool_call_response(
            "Asking",
            vec![ToolCall {
                args: json!({"question": "Which port?"}),
                ..call("ask", "ask")
            }],
        ),
        MockModel::text_response("child done"),
    ]);
    let mut tools = ToolRegistry::new();
    tools.register(crate::tool::ask::AskTool::new());
    let (answer_tx, answer_rx) = mpsc::channel(1);
    let mut loop_ = make_loop(model, tools)
        .with_delegation_depth(1)
        .with_approval_prefix("child/".into())
        .with_answer_receiver(answer_rx);
    let mut events = loop_.event_tx().subscribe();
    let responder = tokio::spawn(async move {
        while let Ok(event) = events.recv().await {
            match event {
                Event::Question(question) => {
                    assert!(question.id.starts_with("child/"));
                    answer_tx
                        .send(Answer::text(question.id, "8080"))
                        .await
                        .unwrap();
                }
                Event::Answer(answer) => return answer,
                Event::Message(_) | Event::Token(_) => panic!("child transcript leaked"),
                _ => {}
            }
        }
        panic!("no answer");
    });
    run_one(&mut loop_, "go").await.unwrap();
    assert_eq!(responder.await.unwrap().answer.as_deref(), Some("8080"));
}

#[tokio::test]
async fn cancelling_while_collecting_reports_withholds_text_and_aborts_children() {
    let model = MockModel::frontier("parent");
    model.push_response(MockModel::text_response("PREMATURE ANSWER"));
    let mut loop_ = make_loop(model, ToolRegistry::new());
    let (abort_tx, abort_rx) = tokio::sync::oneshot::channel();
    let (stopped_tx, stopped_rx) = tokio::sync::oneshot::channel();
    let (approval_tx, _approval_rx) = mpsc::channel(1);
    loop_.subagent_handles.push(crate::harness::SubAgentHandle {
        subagent_id: "child".into(),
        todo_id: "todo".into(),
        agent: "explore".into(),
        description: "test child".into(),
        join_handle: tokio::spawn(async move {
            let _ = abort_rx.await;
            let _ = stopped_tx.send(());
            Err(ReactError::Interrupted)
        }),
        abort_tx,
        approval_tx,
    });
    let (shutdown_tx, shutdown_rx) = mpsc::channel(1);
    let mut watcher = loop_.event_tx().subscribe();
    let mut events = loop_.event_tx().subscribe();
    let interrupter = tokio::spawn(async move {
        while let Ok(event) = watcher.recv().await {
            if matches!(event, Event::ModelCall(_)) {
                shutdown_tx.send(()).await.unwrap();
                return;
            }
        }
    });
    let error = loop_.run_turn("go".into(), shutdown_rx).await.unwrap_err();
    assert!(matches!(error, ReactError::Interrupted));
    interrupter.await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), stopped_rx)
        .await
        .unwrap()
        .unwrap();
    assert!(loop_.subagent_handles.is_empty());
    while let Ok(event) = events.try_recv() {
        assert!(!matches!(event, Event::Token(_) | Event::Message(_)));
    }
}

#[tokio::test]
async fn foreground_reports_remain_tool_results_without_child_transcript_leaks() {
    let parent = MockModel::frontier("parent");
    parent.push_responses(vec![
        MockModel::tool_call_response("Delegating.", vec![delegate("a", "one", false)]),
        MockModel::text_response("Final answer."),
    ]);
    let child = Arc::new(MockModel::frontier("child-one"));
    child.push_response(MockModel::text_response("Child report."));
    let mut registry = AgentRegistry::new();
    registry.insert(profile("one"));
    let mut tools = ToolRegistry::new();
    tools.register(TestTool::new("inspect"));
    tools.register(crate::tool::agent::AgentTool::new(
        "one".into(),
        vec!["one".into()],
    ));
    let mut loop_ = make_loop(parent, tools)
        .with_agent_registry(Arc::new(registry))
        .with_model_resolver(Arc::new(move |_| Some(child.clone() as Arc<dyn Model>)));
    let mut events = loop_.event_tx().subscribe();
    assert_eq!(
        run_one(&mut loop_, "go").await.unwrap(),
        LoopDecision::Complete("Final answer.".into())
    );
    assert!(tool_messages(&loop_)[0].contains("Child report."));
    let messages: Vec<_> = std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|e| match e {
            Event::Message(m) => Some(m.content),
            _ => None,
        })
        .collect();
    assert_eq!(messages, ["Delegating.", "Final answer."]);
}

struct ApprovalTool;

#[async_trait]
impl Tool for ApprovalTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("change", "test write", json!({"type": "object"}))
            .with_category(crate::tool::tool_trait::ToolCategory::Write)
    }

    async fn execute(&self, _args: Value) -> Result<ToolExecutionResult, ToolError> {
        Ok(ToolExecutionResult::output("approved"))
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[tokio::test]
async fn child_approvals_still_bubble_up_with_prefixed_ids() {
    let model = MockModel::frontier("child");
    model.push_responses(vec![
        MockModel::tool_call_response("", vec![call("write", "change")]),
        MockModel::text_response("child done"),
    ]);
    let mut tools = ToolRegistry::new();
    tools.register(ApprovalTool);
    let (approval_tx, approval_rx) = mpsc::channel(1);
    let mut loop_ = make_loop(model, tools)
        .with_delegation_depth(1)
        .with_approval_prefix("child/".into())
        .with_approval_receiver(approval_rx);
    let mut events = loop_.event_tx().subscribe();
    let responder = tokio::spawn(async move {
        while let Ok(event) = events.recv().await {
            match event {
                Event::ApprovalRequest(request) => {
                    assert!(request.id.starts_with("child/"));
                    approval_tx
                        .send(Approval {
                            id: request.id,
                            decision: ApprovalDecision::Allow,
                        })
                        .await
                        .unwrap();
                }
                Event::SubAgentEvent(child) => {
                    if let Event::ToolResult(result) = child.event.as_ref() {
                        assert!(result.ok);
                        assert_eq!(result.output, "approved");
                        return;
                    }
                }
                Event::Message(_) | Event::Token(_) | Event::ToolResult(_) => {
                    panic!("child transcript leaked");
                }
                _ => {}
            }
        }
        panic!("no approved result");
    });
    run_one(&mut loop_, "go").await.unwrap();
    responder.await.unwrap();
}

#[test]
fn scoped_child_events_round_trip_without_becoming_parent_history() {
    let event = Event::SubAgentEvent(SubAgentEvent {
        subagent_id: "child".into(),
        event: Box::new(Event::message(Message {
            role: MessageRole::Assistant,
            content: "child report".into(),
            tool_calls: None,
            tool_call_id: None,
            ts: 1,
            thinking: Some("child thought".into()),
            extras: Default::default(),
        })),
    });
    let encoded = serde_json::to_string(&event).unwrap();
    assert!(encoded.contains("\"type\":\"subagent_event\""));
    let decoded: Event = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, event);
    assert!(
        crate::session::resume::replay_events(&[decoded])
            .0
            .is_empty()
    );
}

#[test]
fn scoped_child_deltas_are_ephemeral_even_when_logged_by_a_consumer() {
    let dir = tempfile::tempdir().unwrap();
    let mut manager = SessionManager::with_storage_root(dir.path().join("sessions"), None).unwrap();
    let id = manager.start_session(dir.path(), dir.path()).unwrap();
    for event in [
        Event::token("child text".into(), 1),
        Event::thinking("child thought".into(), 2),
    ] {
        manager
            .log_event(Event::SubAgentEvent(SubAgentEvent {
                subagent_id: "child".into(),
                event: Box::new(event),
            }))
            .unwrap();
    }
    assert!(manager.load_session(&id).unwrap().1.is_empty());
}
