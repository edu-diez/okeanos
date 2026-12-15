use super::super::*;
use super::common::*;
use crate::events::Answer;
use crate::tool::ask::AskTool;
use serde_json::json;
use tokio::sync::mpsc;

fn ask_call(id: &str, args: Value) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: "ask".into(),
        args,
        status: ToolCallStatus::Pending,
    }
}

fn make_loop_with_ask(model: MockModel) -> ReactLoop<MockModel> {
    let mut tools = ToolRegistry::new();
    tools.register(AskTool::new());
    make_loop(model, tools)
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
async fn provider_label_ambiguity() {
    // When setting up a custom OpenAI-compatible provider, the model should ask
    // for a label/name if the user hasn't specified one
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        // First response: model asks for the provider label
        MockModel::tool_call_response("", vec![ask_call("a1", json!({
            "question": "What label should I use for this custom OpenAI-compatible provider?",
            "options": [
                {"label": "my-company", "description": "Internal company provider"},
                {"label": "local-llm", "description": "Local model server"},
                {"label": "other", "description": "Other provider"}
            ],
            "allow_free_text": true
        }))]),
        // Second response: model continues after getting the answer
        MockModel::text_response("Provider configured with label 'my-company'"),
    ]);

    let (answer_tx, answer_rx) = mpsc::channel(4);
    let mut loop_ = make_loop_with_ask(model).with_answer_receiver(answer_rx);
    let seen = answer_with(&loop_, answer_tx, |q| {
        Answer::text(q.id.clone(), "my-company".to_string())
    });

    let decision = run_one(&mut loop_, "set up a custom OpenAI-compatible provider")
        .await
        .unwrap();
    assert_eq!(
        decision,
        LoopDecision::Complete("Provider configured with label 'my-company'".into())
    );

    let events = seen.await.unwrap();
    let kinds: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            Event::Question(q) => {
                assert!(q.question.contains("label") || q.question.contains("name"));
                assert!(!q.options.is_empty());
                Some("question")
            }
            Event::Answer(_) => Some("answer"),
            Event::ToolResult(_) => Some("result"),
            _ => None,
        })
        .collect();
    assert_eq!(kinds, ["question", "answer", "result"]);

    let msgs = tool_messages(&loop_);
    assert!(
        msgs.iter().any(|m| m.contains("my-company")),
        "Expected 'my-company' in tool messages: {:?}",
        msgs
    );
}

#[tokio::test]
async fn multiple_provider_same_model() {
    // When user says "use gpt-4" with multiple providers configured, model should ask which provider
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::tool_call_response(
            "",
            vec![ask_call(
                "a1",
                json!({
                    "question": "Multiple providers offer gpt-4. Which one should I use?",
                    "options": [
                        {"label": "openai", "description": "Official OpenAI API"},
                        {"label": "openrouter", "description": "OpenRouter gateway"},
                        {"label": "azure", "description": "Azure OpenAI"}
                    ],
                    "allow_free_text": true
                }),
            )],
        ),
        MockModel::text_response("Using gpt-4 via openrouter"),
    ]);

    let (answer_tx, answer_rx) = mpsc::channel(4);
    let mut loop_ = make_loop_with_ask(model).with_answer_receiver(answer_rx);
    let seen = answer_with(&loop_, answer_tx, |q| {
        Answer::text(q.id.clone(), "openrouter".to_string())
    });

    let decision = run_one(&mut loop_, "use gpt-4").await.unwrap();
    assert_eq!(
        decision,
        LoopDecision::Complete("Using gpt-4 via openrouter".into())
    );

    let events = seen.await.unwrap();
    let mut question_emitted = false;
    for e in &events {
        if let Event::Question(q) = e {
            question_emitted = true;
            assert!(
                q.question.to_lowercase().contains("provider")
                    || q.question.to_lowercase().contains("which")
            );
            assert_eq!(q.options.len(), 3);
        }
    }
    assert!(
        question_emitted,
        "Model should ask which provider for gpt-4"
    );

    let msgs = tool_messages(&loop_);
    assert!(
        msgs.iter().any(|m| m.contains("openrouter")),
        "Expected 'openrouter' in tool messages: {:?}",
        msgs
    );
}

#[tokio::test]
async fn no_overask_on_clear_request() {
    // When intent is unambiguous, model should NOT ask clarifying questions
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        // Model should directly respond without asking
        MockModel::text_response("I'll create a simple hello world function in Rust."),
    ]);

    let mut loop_ = make_loop_with_ask(model);
    let mut events = loop_.event_tx().subscribe();
    let _ = run_one(&mut loop_, "create a hello world function in rust")
        .await
        .unwrap();

    // Check that no Question event was emitted
    let mut question_emitted = false;
    while let Ok(event) = events.try_recv() {
        if matches!(event, Event::Question(_)) {
            question_emitted = true;
        }
    }

    assert!(
        !question_emitted,
        "Model should not ask when request is clear"
    );

    let msgs = tool_messages(&loop_);
    // Should have completed without asking
    assert!(msgs.is_empty() || msgs.iter().all(|m| !m.contains("question")));
}

#[tokio::test]
async fn calibration_session_memory() {
    // Model should remember user's preference within a session and not re-prompt the user
    // when the exact same clarification question is asked a second time.
    let db_question = json!({
        "question": "Which database should I use?",
        "options": [
            {"label": "SQLite", "description": "Embedded database"},
            {"label": "PostgreSQL", "description": "Client-server database"}
        ],
        "allow_free_text": false
    });
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        // First turn: model asks for preference
        MockModel::tool_call_response("", vec![ask_call("a1", db_question.clone())]),
        MockModel::text_response("Using SQLite as requested"),
        // Second turn: model calls `ask` again with the same question -> hits clarification_memory
        MockModel::tool_call_response("", vec![ask_call("a2", db_question)]),
        MockModel::text_response("Still using SQLite for the new table"),
    ]);

    let mut loop_ = make_loop_with_ask(model);

    // First turn - answer via option index only (`answer: None`) to verify option resolution caching
    let (answer_tx, answer_rx) = mpsc::channel(4);
    loop_.answer_rx = Some(answer_rx);
    let seen = answer_with(&loop_, answer_tx, |q| Answer {
        id: q.id.clone(),
        status: crate::events::AnswerStatus::Answered,
        option: Some(0),
        answer: None,
    });

    let decision = run_one(&mut loop_, "set up a database for the project")
        .await
        .unwrap();
    assert_eq!(
        decision,
        LoopDecision::Complete("Using SQLite as requested".into())
    );
    let _ = seen.await.unwrap();

    // Second turn - drop answer channel so any live prompt would become `unavailable`.
    // The cache hit must replay "SQLite" without emitting Event::Question or an orphan Event::Answer.
    loop_.answer_rx = None;
    let mut events2 = loop_.event_tx().subscribe();
    let decision2 = run_one(&mut loop_, "create another table in the database")
        .await
        .unwrap();
    assert_eq!(
        decision2,
        LoopDecision::Complete("Still using SQLite for the new table".into())
    );

    let mut question_emitted = false;
    let mut orphan_answer_emitted = false;
    while let Ok(event) = events2.try_recv() {
        match event {
            Event::Question(_) => question_emitted = true,
            Event::Answer(_) => orphan_answer_emitted = true,
            _ => {}
        }
    }

    assert!(
        !question_emitted,
        "Model should not emit Question on clarification_memory cache hit"
    );
    assert!(
        !orphan_answer_emitted,
        "Cache hit must not emit an orphan Answer without a matching Question"
    );

    let msgs = tool_messages(&loop_);
    let sqlite_count = msgs.iter().filter(|m| m.contains("SQLite")).count();
    assert_eq!(
        sqlite_count, 2,
        "Expected cached SQLite answer in both turns' tool results: {:?}",
        msgs
    );
}

#[tokio::test]
async fn generic_yes_no_confirmation_is_not_auto_cached() {
    let confirm = json!({
        "question": "Continue?",
        "options": [
            {"label": "Yes", "description": "Proceed"},
            {"label": "No", "description": "Cancel"}
        ],
        "allow_free_text": false
    });
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::tool_call_response("", vec![ask_call("a1", confirm.clone())]),
        MockModel::text_response("First step done"),
        MockModel::tool_call_response("", vec![ask_call("a2", confirm)]),
        MockModel::text_response("Second step done"),
    ]);

    let mut loop_ = make_loop_with_ask(model);
    let (answer_tx, answer_rx) = mpsc::channel(4);
    loop_.answer_rx = Some(answer_rx);
    let seen1 = answer_with(&loop_, answer_tx.clone(), |q| {
        Answer::text(q.id.clone(), "Yes".to_string())
    });
    run_one(&mut loop_, "step 1").await.unwrap();
    let _ = seen1.await.unwrap();

    // Second confirmation must still prompt the user (not silently reuse "Yes").
    let seen2 = answer_with(&loop_, answer_tx, |q| {
        Answer::text(q.id.clone(), "No".to_string())
    });
    run_one(&mut loop_, "step 2").await.unwrap();
    let _ = seen2.await.unwrap();

    let msgs = tool_messages(&loop_);
    assert!(msgs.last().is_some_and(|m| m.contains("\"No\"")));
}

#[tokio::test]
async fn calibration_max_one_per_turn() {
    // Model should ask at most one clarification per turn
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        // Model asks one question
        MockModel::tool_call_response(
            "",
            vec![ask_call(
                "a1",
                json!({
                    "question": "Which language?",
                    "options": [
                        {"label": "Rust"},
                        {"label": "Python"}
                    ],
                    "allow_free_text": false
                }),
            )],
        ),
        // After answer, model continues (doesn't ask another question in same turn)
        MockModel::text_response("Using Rust"),
    ]);

    let (answer_tx, answer_rx) = mpsc::channel(4);
    let mut loop_ = make_loop_with_ask(model).with_answer_receiver(answer_rx);
    let seen = answer_with(&loop_, answer_tx, |q| {
        Answer::text(q.id.clone(), "Rust".to_string())
    });

    let decision = run_one(&mut loop_, "write a hello world program")
        .await
        .unwrap();
    assert_eq!(decision, LoopDecision::Complete("Using Rust".into()));
    let events = seen.await.unwrap();

    // Check that only one question was asked in this turn
    let mut question_count = 0;
    for e in &events {
        if matches!(e, Event::Question(_)) {
            question_count += 1;
        }
    }

    assert_eq!(question_count, 1, "Only one clarification per turn");
}

#[tokio::test]
async fn ask_tool_works_with_options_and_free_text() {
    // Test the ask tool with both options and free text allowed
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::tool_call_response(
            "",
            vec![ask_call(
                "a1",
                json!({
                    "question": "What framework?",
                    "options": [
                        {"label": "Actix", "description": "Rust web framework"},
                        {"label": "Axum", "description": "Rust web framework"}
                    ],
                    "allow_free_text": true
                }),
            )],
        ),
        MockModel::text_response("Using Warp (user's free text choice)"),
    ]);

    let (answer_tx, answer_rx) = mpsc::channel(4);
    let mut loop_ = make_loop_with_ask(model).with_answer_receiver(answer_rx);
    let seen = answer_with(&loop_, answer_tx, |q| {
        Answer::text(q.id.clone(), "Warp".to_string())
    });

    let decision = run_one(&mut loop_, "choose a web framework").await.unwrap();
    assert_eq!(
        decision,
        LoopDecision::Complete("Using Warp (user's free text choice)".into())
    );
    let events = seen.await.unwrap();

    let mut question_emitted = false;
    for e in &events {
        if let Event::Question(q) = e {
            question_emitted = true;
            assert!(q.allow_free_text);
            assert_eq!(q.options.len(), 2);
        }
    }
    assert!(question_emitted);

    let msgs = tool_messages(&loop_);
    assert!(
        msgs.iter()
            .any(|m| m.contains("Warp") || m.contains("warp")),
        "Expected Warp in tool messages: {:?}",
        msgs
    );
}

#[tokio::test]
async fn dismissed_question_returns_cancelled() {
    // When user dismisses a question, the tool result should be cancelled
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::tool_call_response(
            "",
            vec![ask_call(
                "a1",
                json!({
                    "question": "Continue?",
                    "options": [
                        {"label": "Yes"},
                        {"label": "No"}
                    ],
                    "allow_free_text": false
                }),
            )],
        ),
        MockModel::text_response("User dismissed, proceeding on best assumption"),
    ]);

    let (answer_tx, answer_rx) = mpsc::channel(4);
    let mut loop_ = make_loop_with_ask(model).with_answer_receiver(answer_rx);
    let seen = answer_with(&loop_, answer_tx, |q| Answer::cancelled(q.id.clone()));

    let decision = run_one(&mut loop_, "should I continue?").await.unwrap();
    assert_eq!(
        decision,
        LoopDecision::Complete("User dismissed, proceeding on best assumption".into())
    );
    let events = seen.await.unwrap();

    let mut tool_result = None;
    for e in &events {
        if let Event::ToolResult(r) = e {
            tool_result = Some(r);
        }
    }

    assert!(tool_result.is_some());
    let result = tool_result.unwrap();
    assert!(result.cancelled && result.ok);
    assert!(result.output.contains("cancelled"));
}
