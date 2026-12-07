use super::super::*;
use super::common::*;

#[tokio::test]
async fn second_mock_model_call_reports_cached_tokens_in_status() {
    let model = MockModel::frontier("m");
    let mut second = MockModel::text_response("done");
    second.usage = Some(crate::model::Usage {
        prompt_tokens: 120,
        completion_tokens: 2,
        total_tokens: 122,
        cache_read_tokens: 40,
        ..Default::default()
    });
    model.push_responses(vec![
        MockModel::tool_call_response("", vec![call("1", "a")]),
        second,
    ]);
    let mut tools = ToolRegistry::new();
    tools.register(TestTool::new("a"));
    let mut loop_ = make_loop(model, tools);
    let pricing = std::collections::HashMap::from([(
        "m".to_string(),
        crate::context::ModelPricing {
            input_per_million: 1.0,
            output_per_million: 2.0,
            cache_read_per_million: Some(0.1),
            ..Default::default()
        },
    )]);
    let capabilities = loop_.model_capabilities().clone();
    loop_ = loop_.with_cost_tracker(crate::cost::CostTracker::new(
        crate::cost::CostBudgetConfig::default(),
        "m".into(),
        Arc::new(pricing),
        capabilities,
    ));
    let mut events = loop_.event_tx().subscribe();

    assert_eq!(
        run_one(&mut loop_, "go").await.unwrap(),
        LoopDecision::Complete("done".into())
    );

    let received: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    let status = received.iter().rev().find_map(|event| match event {
        Event::Status(status) => Some(status),
        _ => None,
    });
    assert_eq!(status.unwrap().cache_read_tokens, 40);
    assert_eq!(
        status.unwrap().context.unwrap().used_tokens,
        loop_.context_breakdown().total_tokens,
        "status includes the completed answer, not the previous request or cumulative usage"
    );
    let calls: Vec<_> = received
        .iter()
        .filter_map(|event| match event {
            Event::ModelCall(call) => call.usage.as_ref(),
            _ => None,
        })
        .collect();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].cache_read_tokens, 40);
}

#[tokio::test]
async fn transient_errors_are_retried_with_backoff() {
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::rate_limit_error(0),
        MockModel::rate_limit_error(0),
        MockModel::text_response("ok"),
    ]);
    let mut loop_ = make_loop(model, ToolRegistry::new());

    let decision = run_one(&mut loop_, "go").await.unwrap();
    assert_eq!(decision, LoopDecision::Complete("ok".into()));
    assert_eq!(loop_.retries, 2);
}

#[tokio::test]
async fn context_overflow_without_compaction_is_fatal() {
    let model = MockModel::frontier("m");
    model.push_response(MockModel::context_length_error("too big"));
    let mut loop_ = make_loop(model, ToolRegistry::new());

    let err = run_one(&mut loop_, "go").await.unwrap_err();
    assert!(matches!(
        err,
        ReactError::Model(ModelError::ContextLengthExceeded(_))
    ));
    assert_eq!(loop_.retries, 0);
}

#[tokio::test]
async fn retries_are_announced_with_their_limit() {
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::rate_limit_error(0),
        MockModel::rate_limit_error(0),
        MockModel::text_response("ok"),
    ]);
    let mut loop_ = make_loop(model, ToolRegistry::new());
    let mut events = loop_.event_tx().subscribe();

    run_one(&mut loop_, "go").await.unwrap();

    let mut retries = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let Event::ModelCall(call) = event
            && call.retried
        {
            retries.push((call.attempt, call.retry_limit));
        }
    }
    assert_eq!(retries, vec![(0, Some(3)), (1, Some(3))]);
}

#[tokio::test]
async fn retry_backoff_is_interruptible() {
    let model = MockModel::frontier("m");
    model.push_response(MockModel::rate_limit_error(30));
    let mut loop_ = make_loop(model, ToolRegistry::new());

    let (tx, rx) = mpsc::channel(1);
    tx.send(()).await.unwrap();
    let started = Instant::now();
    let err = loop_.run_turn("go".into(), rx).await.unwrap_err();
    assert!(matches!(err, ReactError::Interrupted), "{err:?}");
    assert!(started.elapsed() < Duration::from_secs(5));
}
