use super::super::*;
use super::common::*;

fn usage_response(text: &str) -> crate::model::mock::MockResponse {
    let mut response = MockModel::text_response(text);
    response.usage = Some(crate::model::Usage {
        prompt_tokens: 1_000_000,
        completion_tokens: 1_000_000,
        total_tokens: 2_000_000,
        ..Default::default()
    });
    response
}

fn limitless_tracker(
    loop_: &ReactLoop<MockModel>,
    priced: &[(&str, f64, f64)],
) -> crate::cost::CostTracker {
    let table = priced
        .iter()
        .map(|(id, input, output)| {
            (
                id.to_string(),
                crate::context::ModelPricing {
                    input_per_million: *input,
                    output_per_million: *output,
                    ..Default::default()
                },
            )
        })
        .collect::<std::collections::HashMap<_, _>>();
    crate::cost::CostTracker::new(
        crate::cost::CostBudgetConfig::default(),
        "m".into(),
        Arc::new(table),
        loop_.model_capabilities().clone(),
    )
}

#[tokio::test]
async fn run_turn_loops_until_model_replies_without_tools() {
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::tool_call_response("", vec![call("1", "a")]),
        MockModel::text_response("here is the answer"),
    ]);
    let mut tools = ToolRegistry::new();
    tools.register(TestTool::new("a"));
    let mut loop_ = make_loop(model, tools);

    let decision = run_one(&mut loop_, "go").await.unwrap();
    assert_eq!(
        decision,
        LoopDecision::Complete("here is the answer".into())
    );
    assert_eq!(tool_messages(&loop_), vec!["a ok".to_string()]);
}

#[tokio::test]
async fn status_reports_estimated_cost_without_any_limit() {
    let model = MockModel::frontier("m");
    let mut first = MockModel::tool_call_response("", vec![call("1", "a")]);
    first.usage = Some(crate::model::Usage {
        prompt_tokens: 100,
        completion_tokens: 50,
        total_tokens: 150,
        ..Default::default()
    });
    model.push_responses(vec![first, usage_response("done")]);
    let mut tools = ToolRegistry::new();
    tools.register(TestTool::new("a"));
    let mut loop_ = make_loop(model, tools);
    let tracker = limitless_tracker(&loop_, &[("m", 2.0, 10.0)]);
    assert!(!tracker.is_enabled());
    loop_ = loop_.with_cost_tracker(tracker);
    let mut events = loop_.event_tx().subscribe();

    run_one(&mut loop_, "go").await.unwrap();

    let received: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    let status = received.iter().rev().find_map(|event| match event {
        Event::Status(status) => Some(status),
        _ => None,
    });
    // Only provider-reported usage is priced, once per call (tool args and
    // results are already inside the next call's prompt tokens):
    // (1M + 100) in at $2 + (1M + 50) out at $10.
    let expected = 1_000_100.0 * 2.0 / 1e6 + 1_000_050.0 * 10.0 / 1e6;
    assert!(
        (status.unwrap().cost_usd - expected).abs() < 1e-9,
        "status cost was {}",
        status.unwrap().cost_usd
    );
}

#[tokio::test]
async fn unknown_pricing_warns_once_and_never_blocks_without_a_cap() {
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::tool_call_response("", vec![call("1", "a")]),
        usage_response("done"),
    ]);
    let mut tools = ToolRegistry::new();
    tools.register(TestTool::new("a"));
    let mut loop_ = make_loop(model, tools);
    let tracker = limitless_tracker(&loop_, &[]);
    loop_ = loop_.with_cost_tracker(tracker);
    let mut events = loop_.event_tx().subscribe();

    assert_eq!(
        run_one(&mut loop_, "go").await.unwrap(),
        LoopDecision::Complete("done".into())
    );

    let received: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    let notices = received
        .iter()
        .filter(|event| {
            matches!(event, Event::Log(log)
                    if log.level == crate::events::LogLevel::Warn
                        && log.message.contains("No pricing known for model 'm'"))
        })
        .count();
    assert_eq!(notices, 1);
    let status = received.iter().rev().find_map(|event| match event {
        Event::Status(status) => Some(status),
        _ => None,
    });
    assert_eq!(status.unwrap().cost_usd, 0.0);
}

#[tokio::test]
async fn tool_failure_is_returned_to_the_model() {
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::tool_call_response("", vec![call("1", "bad"), call("2", "missing")]),
        MockModel::text_response("recovered"),
    ]);
    let mut tools = ToolRegistry::new();
    tools.register(TestTool {
        fail: true,
        ..TestTool::new("bad")
    });
    let mut loop_ = make_loop(model, tools);

    let decision = run_one(&mut loop_, "go").await.unwrap();
    assert_eq!(decision, LoopDecision::Complete("recovered".into()));
    let msgs = tool_messages(&loop_);
    assert_eq!(msgs.len(), 2);
    assert!(msgs[0].starts_with("Error:") && msgs[0].contains("boom"));
    assert!(msgs[1].starts_with("Error:") && msgs[1].contains("unknown tool"));
}

#[tokio::test]
async fn repeated_identical_calls_are_warned_then_stopped() {
    let model = MockModel::frontier("m");
    for i in 0..8 {
        model.push_response(MockModel::tool_call_response(
            "",
            vec![call(&i.to_string(), "a")],
        ));
    }
    let mut tools = ToolRegistry::new();
    tools.register(TestTool::new("a"));
    let mut loop_ = make_loop(model, tools);

    let err = run_one(&mut loop_, "go").await.unwrap_err();
    assert!(matches!(err, ReactError::Stopped { .. }), "{err:?}");
    let msgs = tool_messages(&loop_);
    assert_eq!(msgs.len(), 4);
    assert!(msgs[2].starts_with("Error:") && msgs[2].contains("Do not repeat"));
}

#[tokio::test]
async fn invalid_native_calls_get_one_reduced_request_per_turn() {
    let model = MockModel::frontier("m");
    for id in ["1", "2"] {
        model.push_response(MockModel::tool_call_response(
            "",
            vec![ToolCall {
                args: json!({"path": "snake.py", "old_str": ""}),
                ..call(id, "edit")
            }],
        ));
    }
    model.push_response(MockModel::text_response("blocked"));
    let mut tools = ToolRegistry::new();
    tools.register(
        crate::tool::builtin::EditTool::with_format(crate::tool::builtin::EditFormat::StrReplace)
            .simplified(),
    );
    tools.register(crate::tool::RunTool::new());
    tools.register(TestTool::new("not-in-fallback"));
    let mut loop_ = make_loop(model, tools);

    run_one(&mut loop_, "create snake.py").await.unwrap();
    let requests = loop_.model.requested_tool_names();
    assert!(requests[0].contains(&"not-in-fallback".into()));
    assert_eq!(requests[1], vec!["edit", "run"]);
    assert_eq!(requests[2], requests[0]);
    assert_eq!(loop_.recovery.call_fallback_attempts, 1);
    assert!(
        tool_messages(&loop_)
            .iter()
            .all(|msg| msg.contains("new_str"))
    );
    assert!(loop_.recovery.changed_files.is_empty());

    loop_.model.push_responses(vec![
        MockModel::tool_call_response("", vec![call("3", "edit")]),
        MockModel::text_response("blocked again"),
    ]);
    run_one(&mut loop_, "try again").await.unwrap();
    let requests = loop_.model.requested_tool_names();
    assert_eq!(requests[4], vec!["edit", "run"]);
}

#[tokio::test]
async fn native_spawn_failure_gets_fallback() {
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::tool_call_response(
            "",
            vec![ToolCall {
                args: json!({"command": "okeanos-nonexistent-program", "args": ["--version"]}),
                ..call("1", "run")
            }],
        ),
        MockModel::text_response("blocked"),
    ]);
    let mut tools = ToolRegistry::new();
    tools.register(crate::tool::RunTool::new());
    tools.register(TestTool::new("not-in-fallback"));
    let mut loop_ = make_loop(model, tools);
    loop_.policy = Policy::new(vec!["run".into()]);

    run_one(&mut loop_, "check version").await.unwrap();
    assert_eq!(loop_.model.requested_tool_names()[1], vec!["run"]);
    let output = &tool_messages(&loop_)[0];
    assert!(output.contains("failed to spawn 'okeanos-nonexistent-program'"));
    assert!(output.contains("Put arguments in 'args'"));
}

#[tokio::test]
async fn every_common_command_shape_runs_through_the_loop() {
    let shell_line = "rustc --version && rustc --version";
    let shapes = [
        ("run", json!({"command": "rustc --version"})),
        ("run", json!({"command": "rustc", "args": "--version"})),
        ("run", json!({"command": ["rustc", "--version"]})),
        ("run", json!({"cmd": "rustc --version"})),
        ("bash", json!({"command": "rustc --version"})),
        ("Bash", json!({"command": shell_line})),
        (
            "execute_command",
            json!({"command": "rustc --version", "timeout": 30}),
        ),
        ("shell", json!({"command": ["rustc", "--version"]})),
    ];
    let model = MockModel::frontier("m");
    let mut tools = ToolRegistry::new();
    tools.register(crate::tool::RunTool::new());
    let mut loop_ = make_loop(model, tools);
    loop_.policy = Policy::new(vec!["run".into()]);
    // One turn per shape: canonical forms are identical, which the repeat detector would stop.
    for (i, (name, args)) in shapes.iter().enumerate() {
        loop_.model.push_responses(vec![
            MockModel::tool_call_response(
                "",
                vec![ToolCall {
                    args: args.clone(),
                    ..call(&i.to_string(), name)
                }],
            ),
            MockModel::text_response("done"),
        ]);
        run_one(&mut loop_, "check the compiler").await.unwrap();
    }
    let outputs = tool_messages(&loop_);
    assert_eq!(outputs.len(), shapes.len());
    for ((name, args), output) in shapes.iter().zip(&outputs) {
        assert!(
            output.contains("rustc ") && !output.starts_with("Error"),
            "{name} {args}: {output}"
        );
    }
    let recorded: Vec<_> = loop_
        .conversation()
        .messages()
        .iter()
        .flat_map(|m| m.tool_calls.iter().flatten())
        .map(|c| c.name.clone())
        .collect();
    assert!(recorded.iter().all(|n| n == "run"), "{recorded:?}");
    assert_eq!(loop_.recovery.invalid, 0);
}

#[tokio::test]
async fn text_tool_models_get_the_same_command_normalization() {
    let model = MockModel::small("s");
    assert!(!model.capabilities().tool_calling);
    model.push_responses(vec![
        MockModel::text_response(
            "<tool_call name=\"bash\">{\"cmd\": \"rustc --version\"}</tool_call>",
        ),
        MockModel::text_response("done"),
    ]);
    let mut tools = ToolRegistry::new();
    tools.register(crate::tool::RunTool::new());
    let mut loop_ = make_loop(model, tools);
    loop_.policy = Policy::new(vec!["run".into()]);

    run_one(&mut loop_, "check the compiler").await.unwrap();
    let outputs = tool_messages(&loop_);
    assert!(outputs.iter().any(|o| o.contains("rustc ")), "{outputs:?}");
}

#[tokio::test]
async fn plain_run_command_line_is_split_before_approval() {
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::tool_call_response(
            "",
            vec![ToolCall {
                args: json!({"command": "ls -la"}),
                ..call("1", "run")
            }],
        ),
        MockModel::text_response("done"),
    ]);
    let mut tools = ToolRegistry::new();
    tools.register(crate::tool::RunTool::new());
    let (approval_tx, approval_rx) = mpsc::channel(1);
    let mut loop_ = make_loop(model, tools).with_approval_receiver(approval_rx);
    let mut events = loop_.event_tx().subscribe();
    let responder = tokio::spawn(async move {
        while let Ok(event) = events.recv().await {
            if let Event::ApprovalRequest(request) = event {
                approval_tx
                    .send(Approval {
                        id: request.id,
                        decision: ApprovalDecision::Deny,
                    })
                    .await
                    .unwrap();
                return request.args;
            }
        }
        panic!("run never requested approval");
    });

    run_one(&mut loop_, "list files").await.unwrap();
    assert_eq!(
        responder.await.unwrap(),
        json!({"command": "ls", "args": ["-la"]})
    );
}

#[tokio::test]
async fn refused_call_is_not_asked_again_in_the_same_turn() {
    let identical = || ToolCall {
        args: json!({"command": "ls", "args": ["-la"]}),
        ..call("again", "run")
    };
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::tool_call_response("", vec![identical()]),
        MockModel::tool_call_response("", vec![identical()]),
        MockModel::text_response("done"),
    ]);
    let mut tools = ToolRegistry::new();
    tools.register(crate::tool::RunTool::new());
    let (approval_tx, approval_rx) = mpsc::channel(4);
    let mut loop_ = make_loop(model, tools).with_approval_receiver(approval_rx);
    let mut events = loop_.event_tx().subscribe();
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let asked_by_responder = asked.clone();
    let responder = tokio::spawn(async move {
        while let Ok(event) = events.recv().await {
            if let Event::ApprovalRequest(request) = event {
                asked_by_responder.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                approval_tx
                    .send(Approval {
                        id: request.id,
                        decision: ApprovalDecision::Deny,
                    })
                    .await
                    .unwrap();
            }
        }
    });

    run_one(&mut loop_, "list files").await.unwrap();
    responder.abort();
    let outputs = tool_messages(&loop_);
    assert!(
        outputs.iter().any(|o| o.contains("already refused")),
        "{outputs:?}"
    );
    assert_eq!(
        asked.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the refused call was asked twice"
    );
}

#[tokio::test]
async fn corrected_native_edit_still_requires_and_honors_approval() {
    for decision in [ApprovalDecision::Allow, ApprovalDecision::Deny] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("snake.py");
        let model = MockModel::frontier("m");
        model.push_responses(vec![
            MockModel::tool_call_response(
                "",
                vec![ToolCall {
                    args: json!({"path": path, "old_str": ""}),
                    ..call("invalid", "edit")
                }],
            ),
            MockModel::tool_call_response(
                "",
                vec![ToolCall {
                    args: json!({"path": path, "old_str": "", "new_str": "print('snake')\n"}),
                    ..call("corrected", "edit")
                }],
            ),
            MockModel::text_response("done"),
        ]);
        let mut tools = ToolRegistry::new();
        tools.register(
            crate::tool::builtin::EditTool::with_format(
                crate::tool::builtin::EditFormat::StrReplace,
            )
            .simplified(),
        );
        let (approval_tx, approval_rx) = mpsc::channel(1);
        let mut loop_ = make_loop(model, tools).with_approval_receiver(approval_rx);
        let mut events = loop_.event_tx().subscribe();
        let checked_path = path.clone();
        let allowed = decision == ApprovalDecision::Allow;
        let responder = tokio::spawn(async move {
            while let Ok(event) = events.recv().await {
                if let Event::ApprovalRequest(request) = event {
                    assert!(!checked_path.exists());
                    assert_eq!(request.args["new_str"], "print('snake')\n");
                    approval_tx
                        .send(Approval {
                            id: request.id,
                            decision,
                        })
                        .await
                        .unwrap();
                    return;
                }
            }
            panic!("corrected edit never requested approval");
        });

        run_one(&mut loop_, "create snake.py").await.unwrap();
        responder.await.unwrap();
        assert_eq!(path.exists(), allowed);
        if allowed {
            assert_eq!(std::fs::read_to_string(path).unwrap(), "print('snake')\n");
        }
        assert_eq!(loop_.recovery.call_fallback_attempts, 1);
    }
}

#[tokio::test]
async fn disabled_native_fallback_and_permission_denials_keep_normal_requests() {
    for enabled in [false, true] {
        let model = MockModel::frontier("m");
        model.push_responses(vec![
            MockModel::tool_call_response(
                "",
                vec![ToolCall {
                    args: if enabled {
                        json!({"command": "echo"})
                    } else {
                        json!({})
                    },
                    ..call("1", "run")
                }],
            ),
            MockModel::text_response("blocked"),
        ]);
        let mut tools = ToolRegistry::new();
        tools.register(crate::tool::RunTool::new());
        tools.register(TestTool::new("not-in-fallback"));
        let mut loop_ = make_loop(model, tools);
        loop_.config.fallback.enabled = enabled;
        run_one(&mut loop_, "go").await.unwrap();
        let requests = loop_.model.requested_tool_names();
        assert_eq!(requests[0], requests[1]);
        assert_eq!(loop_.recovery.call_fallback_attempts, 0);
    }
}

#[tokio::test]
async fn repeated_invalid_edits_keep_schema_feedback_until_stopped() {
    let model = MockModel::frontier("m");
    for i in 0..5 {
        model.push_response(MockModel::tool_call_response(
            "",
            vec![ToolCall {
                args: json!({"path": "snake.py", "old_str": ""}),
                ..call(&i.to_string(), "edit")
            }],
        ));
    }
    let mut tools = ToolRegistry::new();
    tools.register(
        crate::tool::builtin::EditTool::with_format(crate::tool::builtin::EditFormat::StrReplace)
            .simplified(),
    );
    let mut loop_ = make_loop(model, tools);
    assert!(matches!(
        run_one(&mut loop_, "create snake.py").await,
        Err(ReactError::Stopped { .. })
    ));
    let messages = tool_messages(&loop_);
    assert_eq!(messages.len(), 4);
    for message in messages {
        assert!(
            message.contains("missing required field `new_str`"),
            "{message}"
        );
        assert!(message.contains("Example: edit"), "{message}");
    }
    assert_eq!(loop_.recovery.calls, 2);
}

#[tokio::test]
async fn a_failed_turn_emits_an_error_event_once() {
    let model = MockModel::frontier("m");
    model.push_response(MockModel::context_length_error("too big"));
    let mut loop_ = make_loop(model, ToolRegistry::new());
    let mut events = loop_.event_tx().subscribe();

    run_one(&mut loop_, "go").await.unwrap_err();

    let mut errors = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let Event::Error(e) = event {
            errors.push(e.code);
        }
    }
    assert_eq!(errors, vec!["model_error".to_string()]);
}

#[tokio::test]
async fn sub_agent_failures_and_interruptions_do_not_emit_error_events() {
    let model = MockModel::frontier("m");
    model.push_response(MockModel::context_length_error("too big"));
    let mut loop_ = make_loop(model, ToolRegistry::new()).with_delegation_depth(1);
    let mut events = loop_.event_tx().subscribe();
    run_one(&mut loop_, "go").await.unwrap_err();
    loop_.report_failure(&ReactError::Interrupted);
    loop_.delegation_depth = 0;
    loop_.report_failure(&ReactError::Interrupted);
    assert!(!std::iter::from_fn(|| events.try_recv().ok()).any(|e| matches!(e, Event::Error(_))));
}

#[test]
fn context_cap_errors_say_what_to_do_next() {
    let cap = crate::context::cap::ContextCapError {
        estimated: 9_000,
        cap: 8_000,
        input: 8_500,
        output: 500,
        cost: 0.0,
    };
    let err = ReactError::ContextCap(cap);
    assert_eq!(err.code(), "context_cap_exceeded");
    let message = err.report_message();
    assert!(
        message.contains("9000 tokens > cap 8000 tokens"),
        "{message}"
    );
    assert!(message.contains("/compact") && message.contains("[context] cap"));
    assert_eq!(
        ReactError::Stopped { reason: "x".into() }.report_message(),
        "loop stopped: x"
    );
}

#[tokio::test]
async fn context_warnings_are_announced_once_per_level_and_not_by_sub_agents() {
    let model = MockModel::frontier("m");
    let capabilities = model.capabilities().clone();
    let mut loop_ = make_loop(model, ToolRegistry::new());
    loop_.conversation = Conversation::new("system".into(), ContextCap::new(1000), capabilities);
    let mut events = loop_.event_tx().subscribe();
    while loop_.conversation.warning_level() == crate::context::WarningLevel::Ok {
        loop_
            .conversation
            .add_user_message("word ".repeat(8))
            .unwrap();
    }

    loop_.announce_context_level();
    loop_.announce_context_level();
    let warnings: Vec<_> = std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|e| match e {
            Event::ContextWarning(w) => Some(w),
            _ => None,
        })
        .collect();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].level, ContextWarningLevel::Warning);
    assert_eq!(warnings[0].max_tokens, 1000);
    assert!(warnings[0].used_tokens >= 850);

    loop_.context_warned = None;
    loop_.delegation_depth = 1;
    loop_.announce_context_level();
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn limits_reset_between_turns() {
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::text_response("one"),
        MockModel::text_response("two"),
    ]);
    let mut loop_ = make_loop(model, ToolRegistry::new());
    loop_.config.max_elapsed_sec = Some(1);

    run_one(&mut loop_, "first").await.unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let decision = run_one(&mut loop_, "second").await.unwrap();
    assert_eq!(decision, LoopDecision::Complete("two".into()));
}

#[tokio::test]
async fn no_time_limit_by_default_and_a_set_one_still_stops_the_turn() {
    assert_eq!(ReactConfig::default().max_elapsed_sec, None);

    let model = MockModel::frontier("m");
    model.push_responses(vec![MockModel::text_response("done")]);
    let mut loop_ = make_loop(model, ToolRegistry::new());
    loop_.config.max_elapsed_sec = Some(0);
    let err = run_one(&mut loop_, "go").await.unwrap_err();
    assert!(
        matches!(err, ReactError::MaxElapsed { max_elapsed_sec: 0 }),
        "{err:?}"
    );
}
