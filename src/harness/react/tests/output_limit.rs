use super::super::*;
use super::common::*;

fn thinking_only() -> crate::model::mock::MockResponse {
    let mut response = MockModel::text_response("");
    response.thinking = Some("The user wants a snake game...".into());
    MockModel::truncated(response)
}

fn user_messages(loop_: &ReactLoop<MockModel>) -> Vec<String> {
    loop_
        .conversation()
        .messages()
        .iter()
        .filter(|m| m.role == MessageRole::User)
        .map(|m| m.content.clone())
        .collect()
}

fn with_max_output(model: MockModel, max_output: usize) -> MockModel {
    let mut caps = model.capabilities().clone();
    caps.max_output = max_output;
    MockModel::new(caps, model.model_id().to_string())
}

#[tokio::test]
async fn cut_off_thinking_gets_feedback_and_stops_instead_of_looping() {
    let model = MockModel::frontier("m");
    for _ in 0..10 {
        model.push_response(thinking_only());
    }
    let mut loop_ = make_loop(model, ToolRegistry::new());

    let err = run_one(&mut loop_, "create a snake game")
        .await
        .unwrap_err();

    let ReactError::Stopped { reason } = err else {
        panic!("expected a stop, got {err:?}");
    };
    assert!(
        reason.contains("3 times") && reason.contains("max_output"),
        "{reason}"
    );
    assert_eq!(loop_.model().remaining_responses(), 7);
    let feedback = user_messages(&loop_);
    assert_eq!(feedback.len(), 3, "{feedback:?}");
    assert!(feedback[1].contains("8192-token output limit"));
    assert!(feedback[1].contains("before any answer or tool call"));
    assert!(feedback[1].contains("empty `old_str`"));
}

#[tokio::test]
async fn cut_off_tool_call_is_never_executed() {
    let model = MockModel::frontier("m");
    let mut cut = call("2", "write_file");
    cut.args = Value::Null;
    model.push_responses(vec![
        MockModel::truncated(MockModel::tool_call_response("", vec![call("1", "a"), cut])),
        MockModel::text_response("done"),
    ]);
    let complete = TestTool::new("a");
    let complete_runs = complete.max_active.clone();
    let partial = TestTool::new("write_file");
    let partial_runs = partial.max_active.clone();
    let mut tools = ToolRegistry::new();
    tools.register(complete);
    tools.register(partial);
    let mut loop_ = make_loop(model, tools);

    let decision = run_one(&mut loop_, "go").await.unwrap();

    assert_eq!(decision, LoopDecision::Complete("done".into()));
    assert_eq!(complete_runs.load(Ordering::SeqCst), 1);
    assert_eq!(partial_runs.load(Ordering::SeqCst), 0);
    let results = tool_messages(&loop_);
    assert_eq!(results[0], "a ok");
    assert!(
        results[1].contains("`write_file` call was incomplete")
            && results[1].contains("NOT executed"),
        "{}",
        results[1]
    );
    let stored = loop_.conversation().messages()[1]
        .tool_calls
        .clone()
        .unwrap();
    assert_eq!(stored[1].args, json!({}));
}

#[tokio::test]
async fn cut_off_reply_raises_the_output_budget_when_the_model_allows_it() {
    let model = with_max_output(MockModel::frontier("m"), 32_768);
    model.push_responses(vec![thinking_only(), MockModel::text_response("done")]);
    let mut loop_ = make_loop(model, ToolRegistry::new());
    loop_.config.generation_params.max_tokens = Some(4_096);

    let decision = run_one(&mut loop_, "go").await.unwrap();

    assert_eq!(decision, LoopDecision::Complete("done".into()));
    assert_eq!(
        loop_.model().requested_max_tokens(),
        vec![Some(4_096), Some(8_192)]
    );
}

#[tokio::test]
async fn cut_off_text_tool_call_is_not_repaired_and_executed() {
    let model = MockModel::small("s");
    model.push_responses(vec![
        MockModel::truncated(MockModel::text_response(
            "<tool_call name=\"a\">{}</tool_call>\n<tool_call name=\"b\">{\"content\": \"import curses",
        )),
        MockModel::text_response("done"),
    ]);
    let complete = TestTool::new("a");
    let complete_runs = complete.max_active.clone();
    let partial = TestTool::new("b");
    let partial_runs = partial.max_active.clone();
    let mut tools = ToolRegistry::new();
    tools.register(complete);
    tools.register(partial);
    let mut loop_ = make_loop(model, tools);

    let decision = run_one(&mut loop_, "go").await.unwrap();

    assert_eq!(decision, LoopDecision::Complete("done".into()));
    assert_eq!(complete_runs.load(Ordering::SeqCst), 1);
    assert_eq!(partial_runs.load(Ordering::SeqCst), 0);
    let feedback = user_messages(&loop_);
    assert!(
        feedback[1].contains("`b` call was incomplete"),
        "{feedback:?}"
    );
}

#[tokio::test]
async fn an_empty_reply_is_nudged_once() {
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::text_response(""),
        MockModel::text_response("answer"),
    ]);
    let mut loop_ = make_loop(model, ToolRegistry::new());
    assert_eq!(
        run_one(&mut loop_, "go").await.unwrap(),
        LoopDecision::Complete("answer".into())
    );
    assert!(user_messages(&loop_)[1].contains("reply was empty"));

    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::text_response(""),
        MockModel::text_response(" "),
    ]);
    let mut loop_ = make_loop(model, ToolRegistry::new());
    assert_eq!(
        run_one(&mut loop_, "go").await.unwrap(),
        LoopDecision::Complete(" ".into())
    );
}
