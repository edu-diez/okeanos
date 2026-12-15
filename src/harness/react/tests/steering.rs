use super::super::*;
use super::common::*;

/// Sends a steering message while it runs, like a user typing during a tool call.
struct SteeringTool {
    inbox: crate::harness::steering::SteerInbox,
    message: &'static str,
    sent: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl Tool for SteeringTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("work", "does work", json!({"type": "object"}))
    }

    async fn execute(&self, _args: Value) -> Result<ToolExecutionResult, ToolError> {
        if !self.sent.swap(true, Ordering::SeqCst) {
            self.inbox.send(self.message).unwrap();
        }
        tokio::task::yield_now().await;
        Ok(ToolExecutionResult::output("work done"))
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

fn steerable_loop(
    model: MockModel,
    tools: ToolRegistry,
) -> (ReactLoop<MockModel>, crate::harness::steering::SteerInbox) {
    let inbox = crate::harness::steering::SteerInbox::default();
    (make_loop(model, tools).with_steering(inbox.clone()), inbox)
}

fn roles(loop_: &ReactLoop<MockModel>) -> Vec<(MessageRole, String)> {
    loop_
        .conversation()
        .messages()
        .iter()
        .map(|m| (m.role.clone(), m.content.clone()))
        .collect()
}

#[tokio::test]
async fn a_steering_message_lands_after_the_tool_result_never_inside_the_pair() {
    let inbox = crate::harness::steering::SteerInbox::default();
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::tool_call_response("", vec![call("1", "work"), call("2", "work")]),
        MockModel::text_response("switching to sqlite"),
    ]);
    let mut tools = ToolRegistry::new();
    tools.register(SteeringTool {
        inbox: inbox.clone(),
        message: "use sqlite instead",
        sent: Default::default(),
    });
    let mut loop_ = make_loop(model, tools).with_steering(inbox);
    let mut events = loop_.event_tx().subscribe();

    let decision = run_one(&mut loop_, "set up storage").await.unwrap();
    assert_eq!(
        decision,
        LoopDecision::Complete("switching to sqlite".into())
    );

    let history = roles(&loop_);
    let kinds: Vec<MessageRole> = history.iter().map(|(r, _)| r.clone()).collect();
    assert_eq!(
        kinds,
        [
            MessageRole::User,
            MessageRole::Assistant,
            MessageRole::Tool,
            MessageRole::Tool,
            MessageRole::User,
            MessageRole::Assistant,
        ],
        "both results come before the steering message"
    );
    assert_eq!(history[4].1, "use sqlite instead");
    assert!(loop_.conversation().messages()[4].extras.steered);
    assert!(!loop_.conversation().messages()[0].extras.steered);

    let steered: Vec<Message> = std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|e| match e {
            Event::Message(m) if m.extras.steered => Some(m),
            _ => None,
        })
        .collect();
    assert_eq!(steered.len(), 1);
    assert_eq!(steered[0].role, MessageRole::User);
    assert_eq!(steered[0].content, "use sqlite instead");
    assert!(!loop_.steer.as_ref().unwrap().has_pending());
}

#[tokio::test]
async fn a_reply_does_not_end_the_turn_while_a_steering_message_waits() {
    let mut model = MockModel::frontier("m");
    model.set_streaming(true);
    model.push_responses(vec![
        MockModel::text_response("all done, nothing else to do here"),
        MockModel::text_response("ok, doing the other thing"),
    ]);
    let (mut loop_, inbox) = steerable_loop(model, ToolRegistry::new());
    // Sent while the first reply streams: the turn is open from the start.
    let sender = inbox.clone();
    let mut events = loop_.event_tx().subscribe();
    let watcher = tokio::spawn(async move {
        while let Ok(event) = events.recv().await {
            if matches!(event, Event::Token(_)) {
                sender.send("actually, do the other thing").unwrap();
                return;
            }
        }
    });

    let decision = run_one(&mut loop_, "go").await.unwrap();
    watcher.await.unwrap();
    assert_eq!(
        decision,
        LoopDecision::Complete("ok, doing the other thing".into())
    );
    let history = roles(&loop_);
    assert_eq!(history[0].1, "go");
    assert_eq!(history[1].1, "all done, nothing else to do here");
    assert_eq!(history[2].1, "actually, do the other thing");
    assert_eq!(history[3].1, "ok, doing the other thing");
}

#[tokio::test]
async fn steering_is_refused_outside_a_turn() {
    let (mut loop_, inbox) = steerable_loop(MockModel::frontier("m"), ToolRegistry::new());
    loop_.model.push_response(MockModel::text_response("hi"));
    let not_running = Err(crate::harness::steering::SteerError::NotRunning);
    assert_eq!(inbox.send("too early"), not_running);

    run_one(&mut loop_, "go").await.unwrap();
    assert!(!inbox.is_open(), "closed once the turn ended");
    assert_eq!(inbox.send("late"), not_running);
}

#[tokio::test]
async fn undelivered_steering_stays_in_the_inbox_when_the_turn_fails() {
    let inbox = crate::harness::steering::SteerInbox::default();
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::tool_call_response("", vec![call("1", "work")]),
        MockModel::text_response("never reached"),
    ]);
    let mut tools = ToolRegistry::new();
    tools.register(SteeringTool {
        inbox: inbox.clone(),
        message: "too late to matter",
        sent: Default::default(),
    });
    let mut loop_ = make_loop(model, tools).with_steering(inbox.clone());
    // The turn hits its iteration limit right after the tool call, before the boundary
    // where steering is delivered.
    loop_.config.max_iterations = Some(1);

    let err = run_one(&mut loop_, "go").await.unwrap_err();

    assert!(matches!(err, ReactError::MaxIterations { .. }), "{err:?}");
    assert!(!inbox.is_open());
    assert_eq!(inbox.take_unsent(), vec!["too late to matter".to_string()]);
    assert_eq!(
        loop_
            .conversation()
            .messages()
            .iter()
            .filter(|m| m.extras.steered)
            .count(),
        0
    );
}

#[tokio::test]
async fn steering_survives_a_provider_retry() {
    let mut model = MockModel::frontier("m");
    model.set_streaming(true);
    model.push_responses(vec![
        MockModel::rate_limit_error(0),
        MockModel::text_response("first answer, long enough to stream"),
        MockModel::text_response("steered answer"),
    ]);
    let (mut loop_, inbox) = steerable_loop(model, ToolRegistry::new());
    let sender = inbox.clone();
    let mut events = loop_.event_tx().subscribe();
    let watcher = tokio::spawn(async move {
        while let Ok(event) = events.recv().await {
            if let Event::ModelCall(call) = &event
                && call.retried
            {
                sender.send("keep it short").unwrap();
                return;
            }
        }
    });

    let decision = run_one(&mut loop_, "go").await.unwrap();
    watcher.await.unwrap();
    assert_eq!(decision, LoopDecision::Complete("steered answer".into()));
    let history = roles(&loop_);
    assert_eq!(
        history.iter().map(|(_, c)| c.as_str()).collect::<Vec<_>>(),
        [
            "go",
            "first answer, long enough to stream",
            "keep it short",
            "steered answer"
        ]
    );
}

#[tokio::test]
async fn an_oversized_steering_message_compacts_once_instead_of_failing() {
    let model = MockModel::frontier("m");
    let capabilities = model.capabilities().clone();
    model.push_response(MockModel::text_response("## Goal\nbig task"));
    let (mut loop_, inbox) = steerable_loop(model, ToolRegistry::new());
    loop_.conversation = Conversation::new("s".into(), ContextCap::new(2000), capabilities);
    loop_ = loop_.with_compaction(crate::context::compaction::CompactionConfig {
        preserve_recent_tokens: 100,
        ..Default::default()
    });
    for i in 0..6 {
        let text = format!("older request {i} {}", "x".repeat(400));
        loop_.conversation.add_user_message(text).unwrap();
        loop_
            .conversation
            .add_assistant_message("ok".into(), None, None)
            .unwrap();
    }
    let mut events = loop_.event_tx().subscribe();
    inbox.open();
    // Fits once the history is summarized, not before.
    inbox.send(&"z".repeat(6000)).unwrap();

    loop_.inject_steering().await.unwrap();

    assert!(
        std::iter::from_fn(|| events.try_recv().ok()).any(|e| matches!(e, Event::Compaction(_))),
        "the cap forced a compaction"
    );
    let last = loop_.conversation.messages().last().unwrap();
    assert!(last.extras.steered && last.content.starts_with("zzz"));
    assert!(!inbox.has_pending());
}

#[tokio::test]
async fn a_steering_message_that_cannot_fit_ends_the_turn_with_the_cap_error() {
    let model = MockModel::frontier("m");
    let capabilities = model.capabilities().clone();
    let (mut loop_, inbox) = steerable_loop(model, ToolRegistry::new());
    loop_.conversation = Conversation::new("s".into(), ContextCap::new(300), capabilities);
    inbox.open();
    inbox.send(&"w".repeat(4000)).unwrap();
    let err = loop_.inject_steering().await.unwrap_err();
    assert_eq!(err.code(), "context_cap_exceeded");
    assert!(inbox.has_pending(), "kept for the caller, not lost");
    assert_eq!(loop_.conversation.message_count(), 0);
}

#[tokio::test]
async fn steering_restarts_stall_detection() {
    let (mut loop_, inbox) = steerable_loop(MockModel::frontier("m"), ToolRegistry::new());
    for _ in 0..4 {
        loop_.stall.observe_call("a", &json!({}));
    }
    assert!(matches!(
        loop_.stall.observe_call("a", &json!({})),
        stall::Verdict::Stop(_)
    ));
    inbox.open();
    inbox.send("try something else").unwrap();
    loop_.inject_steering().await.unwrap();
    assert_eq!(
        loop_.stall.observe_call("a", &json!({})),
        stall::Verdict::Continue
    );
}

#[tokio::test]
async fn a_steering_message_a_prompt_hook_blocks_is_dropped_with_a_warning() {
    let (mut loop_, inbox) = steerable_loop(MockModel::frontier("m"), ToolRegistry::new());
    let hook = crate::harness::hooks::HookConfig {
        event: crate::harness::hooks::HookEvent::UserPromptSubmit,
        matcher: None,
        command: "echo no 1>&2 && exit 2".into(),
        timeout_secs: None,
        fail_closed: false,
    };
    loop_ = loop_.with_hooks(Arc::new(
        crate::harness::hooks::Hooks::new(&[hook], None).unwrap(),
    ));
    let mut events = loop_.event_tx().subscribe();
    inbox.open();
    inbox.send("blocked please").unwrap();

    loop_.inject_steering().await.unwrap();

    assert_eq!(loop_.conversation.message_count(), 0);
    assert!(!inbox.has_pending());
    assert!(
        std::iter::from_fn(|| events.try_recv().ok())
            .any(|e| matches!(e, Event::Log(l) if l.message.contains("blocked by hook")))
    );
}
