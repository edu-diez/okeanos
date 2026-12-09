use super::super::*;
use super::common::*;

#[tokio::test]
async fn invalid_read_batch_uses_validation_and_native_fallback() {
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::tool_call_response("", vec![call("1", "read"), call("2", "read")]),
        MockModel::text_response("blocked"),
    ]);
    let mut tools = ToolRegistry::new();
    tools.register(crate::tool::ReadTool::new());
    tools.register(TestTool::new("not-in-fallback"));
    let mut loop_ = make_loop(model, tools);

    run_one(&mut loop_, "read files").await.unwrap();

    assert_eq!(loop_.model.requested_tool_names()[1], vec!["read"]);
    assert_eq!(loop_.recovery.invalid, 2);
    for message in tool_messages(&loop_) {
        assert!(
            message.contains("missing required field `path`"),
            "{message}"
        );
    }
}

#[tokio::test]
async fn read_only_calls_run_concurrently_and_keep_order() {
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::tool_call_response("", vec![call("1", "a"), call("2", "b")]),
        MockModel::text_response("done"),
    ]);
    let max_active = Arc::new(AtomicUsize::new(0));
    let active = Arc::new(AtomicUsize::new(0));
    let mut tools = ToolRegistry::new();
    for name in ["a", "b"] {
        tools.register(TestTool {
            delay_ms: 50,
            active: active.clone(),
            max_active: max_active.clone(),
            ..TestTool::new(name)
        });
    }
    let mut loop_ = make_loop(model, tools);

    run_one(&mut loop_, "go").await.unwrap();
    assert_eq!(max_active.load(Ordering::SeqCst), 2);
    assert_eq!(
        tool_messages(&loop_),
        vec!["a ok".to_string(), "b ok".to_string()]
    );
}

#[tokio::test]
async fn max_parallel_tools_caps_concurrency() {
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::tool_call_response("", vec![call("1", "a"), call("2", "b"), call("3", "c")]),
        MockModel::text_response("done"),
    ]);
    let max_active = Arc::new(AtomicUsize::new(0));
    let mut tools = ToolRegistry::new();
    for name in ["a", "b", "c"] {
        let mut t = TestTool::new(name);
        t.delay_ms = 30;
        t.max_active = max_active.clone();
        t.active = Arc::new(AtomicUsize::new(0));
        tools.register(t);
    }
    let mut loop_ = make_loop(model, tools);
    loop_.recovery.max_parallel = Some(1);

    run_one(&mut loop_, "go").await.unwrap();
    assert_eq!(max_active.load(Ordering::SeqCst), 1);
}
