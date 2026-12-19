use super::super::*;
use super::common::*;

fn ask_call(id: &str, args: Value) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: "ask".into(),
        args,
        status: ToolCallStatus::Pending,
    }
}

fn ask_loop(first: ToolCall) -> ReactLoop<MockModel> {
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::tool_call_response("", vec![first]),
        MockModel::text_response("done"),
    ]);
    let mut tools = ToolRegistry::new();
    tools.register(crate::tool::ask::AskTool::new());
    make_loop(model, tools)
}

fn which_db() -> Value {
    json!({
        "question": "Which database?",
        "options": [{"label": "SQLite"}, {"label": "Postgres", "description": "hosted"}]
    })
}

/// Answers the first question with `reply` and returns the events seen up to the result.
fn answer_with(
    loop_: &ReactLoop<MockModel>,
    answer_tx: mpsc::Sender<Answer>,
    reply: impl FnOnce(&crate::events::Question) -> Answer + Send + 'static,
) -> tokio::task::JoinHandle<Vec<Event>> {
    let mut events = loop_.event_tx().subscribe();
    tokio::spawn(async move {
        let mut seen = Vec::new();
        let mut reply = Some(reply);
        while let Ok(event) = events.recv().await {
            if let Event::Question(q) = &event
                && let Some(reply) = reply.take()
            {
                answer_tx.send(reply(q)).await.unwrap();
            }
            let done = matches!(event, Event::ToolResult(_));
            seen.push(event);
            if done {
                break;
            }
        }
        seen
    })
}

#[tokio::test]
async fn ask_pauses_until_the_answer_arrives_and_the_model_continues() {
    let (answer_tx, answer_rx) = mpsc::channel(4);
    let mut loop_ = ask_loop(ask_call("a1", which_db())).with_answer_receiver(answer_rx);
    let seen = answer_with(&loop_, answer_tx, |q| {
        Answer::choice(q.id.clone(), 1, "Postgres")
    });

    let decision = run_one(&mut loop_, "set up storage").await.unwrap();
    assert_eq!(decision, LoopDecision::Complete("done".into()));

    let events = seen.await.unwrap();
    let kinds: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            Event::Question(q) => {
                assert_eq!(q.question, "Which database?");
                assert!(q.allow_free_text);
                assert_eq!(q.options[1].description.as_deref(), Some("hosted"));
                Some("question")
            }
            Event::Answer(_) => Some("answer"),
            Event::ToolResult(_) => Some("result"),
            _ => None,
        })
        .collect();
    assert_eq!(kinds, ["question", "answer", "result"]);

    let msgs = tool_messages(&loop_);
    let result: Value = serde_json::from_str(&msgs[0]).unwrap();
    assert_eq!(result["status"], "answered");
    assert_eq!(result["answer"], "Postgres");
}

#[tokio::test]
async fn a_dismissed_question_is_a_cancelled_tool_result() {
    let (answer_tx, answer_rx) = mpsc::channel(4);
    let mut loop_ = ask_loop(ask_call("a1", which_db())).with_answer_receiver(answer_rx);
    let seen = answer_with(&loop_, answer_tx, |q| Answer::cancelled(q.id.clone()));

    run_one(&mut loop_, "go").await.unwrap();

    let result = seen
        .await
        .unwrap()
        .into_iter()
        .find_map(|e| match e {
            Event::ToolResult(r) => Some(r),
            _ => None,
        })
        .unwrap();
    assert!(result.cancelled && result.ok);
    assert!(result.output.contains("\"cancelled\""));
}

#[tokio::test]
async fn without_an_answer_channel_the_question_is_unavailable() {
    let mut loop_ = ask_loop(ask_call("a1", json!({"question": "Which port?"})));
    let mut events = loop_.event_tx().subscribe();

    run_one(&mut loop_, "go").await.unwrap();

    let mut answer = None;
    while let Ok(event) = events.try_recv() {
        if let Event::Answer(a) = event {
            answer = Some(a);
        }
    }
    assert_eq!(
        answer.unwrap().status,
        crate::events::AnswerStatus::Unavailable
    );
    assert!(tool_messages(&loop_)[0].contains("best assumption"));
}

#[tokio::test]
async fn invalid_questions_and_answers_come_back_as_readable_errors() {
    let mut loop_ = ask_loop(ask_call(
        "a1",
        json!({"question": "x", "options": [{"label": "only"}]}),
    ));
    let mut events = loop_.event_tx().subscribe();
    run_one(&mut loop_, "go").await.unwrap();
    let msgs = tool_messages(&loop_);
    assert!(
        msgs[0].starts_with("Error:") && msgs[0].contains("2-8"),
        "{msgs:?}"
    );
    while let Ok(event) = events.try_recv() {
        assert!(!matches!(event, Event::Question(_)), "nothing was asked");
    }

    // An answer outside a closed set of options is rejected, not passed on.
    let (answer_tx, answer_rx) = mpsc::channel(4);
    let mut closed = which_db();
    closed["allow_free_text"] = json!(false);
    let mut loop_ = ask_loop(ask_call("a1", closed)).with_answer_receiver(answer_rx);
    let _seen = answer_with(&loop_, answer_tx, |q| Answer::text(q.id.clone(), "MySQL"));
    run_one(&mut loop_, "go").await.unwrap();
    assert!(tool_messages(&loop_)[0].contains("not one of the options"));
}

#[tokio::test]
async fn interrupting_an_open_question_cancels_it_and_the_turn() {
    let (_answer_tx, answer_rx) = mpsc::channel(4);
    let mut loop_ = ask_loop(ask_call("a1", which_db())).with_answer_receiver(answer_rx);
    let mut events = loop_.event_tx().subscribe();
    let mut watcher = loop_.event_tx().subscribe();
    let (shutdown_tx, shutdown_rx) = mpsc::channel(1);
    tokio::spawn(async move {
        while let Ok(event) = events.recv().await {
            if matches!(event, Event::Question(_)) {
                shutdown_tx.send(()).await.unwrap();
                return;
            }
        }
    });

    let err = loop_.run_turn("go".into(), shutdown_rx).await.unwrap_err();
    assert!(matches!(err, ReactError::Interrupted));
    let mut resolved = None;
    while let Ok(event) = watcher.try_recv() {
        if let Event::Answer(a) = event {
            resolved = Some(a.status);
        }
    }
    assert_eq!(resolved, Some(crate::events::AnswerStatus::Cancelled));
}

#[tokio::test]
async fn the_answer_router_delivers_sub_agent_answers_by_id_prefix() {
    let (answer_tx, answer_rx) = mpsc::channel(4);
    let mut loop_ =
        make_loop(MockModel::frontier("m"), ToolRegistry::new()).with_answer_receiver(answer_rx);
    assert!(loop_.ensure_answer_router());
    let (child_tx, mut child_rx) = mpsc::channel(4);
    loop_
        .answer_routes
        .lock()
        .unwrap()
        .insert("subagent-1".into(), child_tx);

    answer_tx
        .send(Answer::text("subagent-1/question-1", "for the child"))
        .await
        .unwrap();
    answer_tx
        .send(Answer::text("question-1", "for the parent"))
        .await
        .unwrap();

    assert_eq!(
        child_rx.recv().await.unwrap().answer.as_deref(),
        Some("for the child")
    );
    let (_keep_alive, shutdown_rx) = mpsc::channel::<()>(1);
    let mut shutdown_rx = shutdown_rx;
    let answer = loop_
        .wait_for_answer("question-1", &mut shutdown_rx)
        .await
        .unwrap();
    assert_eq!(answer.answer.as_deref(), Some("for the parent"));
}
