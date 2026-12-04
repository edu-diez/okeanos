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
