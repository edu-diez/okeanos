use super::super::*;

use super::super::prompt::goal_reminder;
use super::common::*;

#[test]
fn normal_and_fallback_requests_describe_the_execution_workspace() {
    let dir = tempfile::tempdir().unwrap();
    for model in [MockModel::small("small"), MockModel::frontier("frontier")] {
        let mut tools = ToolRegistry::new();
        tools.register(crate::tool::RunTool::new().with_working_dir(dir.path().to_path_buf()));
        tools.register(TestTool::new("not-in-fallback"));
        let loop_ =
            make_loop(model, tools).with_project_root(dir.path().join("not-the-process-cwd"));
        let normal = loop_.build_model_messages();
        let fallback = loop_.build_simpler_model_messages();
        for request in [&normal, &fallback] {
            let system = &request[0].content;
            assert!(system.contains(&format!("Host OS: {}", std::env::consts::OS)));
            assert!(system.contains(&serde_json::json!(dir.path()).to_string()));
            assert!(!system.contains("not-the-process-cwd"));
        }
        assert!(!fallback[0].content.contains("not-in-fallback"));
        let report = loop_.context_breakdown_for(&normal);
        assert!(
            report.system_prompt.tokens
                > crate::context::TokenCounter.count_message("system", "system")
        );
    }
}

#[test]
fn text_only_requests_encode_tool_results_as_user_messages() {
    let mut loop_ = make_loop(MockModel::small("small"), ToolRegistry::new());
    loop_
        .conversation
        .add_user_message("do the task".into())
        .unwrap();
    loop_
        .conversation
        .add_assistant_message(
            String::new(),
            Some(vec![crate::events::ToolCall {
                id: "call-1".into(),
                name: "read".into(),
                args: serde_json::json!({"path": "file"}),
                status: crate::events::ToolCallStatus::Pending,
            }]),
            None,
        )
        .unwrap();
    loop_
        .conversation
        .add_tool_message("file contents".into(), "call-1".into())
        .unwrap();

    let request = loop_.build_model_messages();
    assert!(
        request
            .iter()
            .all(|message| message.role != ModelRole::Tool)
    );
    assert!(
        request
            .iter()
            .any(|message| message.content.contains("<tool_call name=\"read\">"))
    );
    assert!(
        request
            .iter()
            .any(|message| message.content.contains("Tool result:\nfile contents"))
    );
}

#[test]
fn fallback_keeps_the_original_task_and_compact_project_context() {
    let mut loop_ = make_loop(MockModel::small("small"), ToolRegistry::new());
    let components = crate::context::conversation::PromptComponents {
        instructions: vec![crate::context::memory::InstructionFile {
            path: "AGENTS.md".into(),
            content: "follow project conventions".into(),
            omitted_bytes: 0,
        }],
        memory_index: "memory topic index".into(),
        skills_index: "available skill index".into(),
    };
    let mut conversation = Conversation::with_system_prompt_components(
        "system".into(),
        100_000,
        loop_.model.capabilities().clone(),
        components,
    );
    conversation
        .add_user_message("original task".into())
        .unwrap();
    for i in 0..4 {
        conversation
            .add_assistant_message(format!("work {i}"), None, None)
            .unwrap();
        conversation
            .add_tool_message(format!("result {i}"), format!("call-{i}"))
            .unwrap();
    }
    loop_.conversation = conversation;

    let request = loop_.build_simpler_model_messages();
    assert!(request[0].content.contains("follow project conventions"));
    assert!(request[0].content.contains("memory topic index"));
    assert!(request[0].content.contains("available skill index"));
    assert!(
        request
            .iter()
            .any(|message| message.content == "original task")
    );
}

#[tokio::test]
async fn text_validation_feedback_and_schemas_survive_fallback() {
    let mut tools = ToolRegistry::new();
    tools.register(crate::tool::RunTool::new());
    tools.register(TestTool::new("not-in-fallback"));
    let mut loop_ = make_loop(MockModel::small("small"), tools);
    loop_.config.fallback.reduced_tool_set = vec!["run".into()];
    let (_tx, mut shutdown_rx) = mpsc::channel(1);
    let result = loop_
        .execute_text_tool_calls_once(
            "<tool_call name=\"run\">{}</tool_call>",
            &mut shutdown_rx,
            None,
        )
        .await;
    assert!(matches!(result, Err(ReactError::Tool(_))));
    let request = loop_.build_simpler_model_messages();
    assert!(request[0].content.contains("required: command"));
    assert!(request[0].content.contains("Executable name or path only"));
    assert!(!request[0].content.contains("not-in-fallback"));
    assert!(request.last().unwrap().content.contains("command"));
    assert!(
        request
            .last()
            .unwrap()
            .content
            .contains("rejected before execution")
    );
    assert!(tool_messages(&loop_).is_empty());
}

#[test]
fn goal_reminder_only_when_task_is_far_behind_a_tool_result() {
    let msg = |role, content: &str| ModelMessage {
        role,
        content: content.to_string(),
        ..Default::default()
    };
    let mut msgs = vec![
        msg(ModelRole::System, "sys"),
        msg(ModelRole::User, "rename foo"),
    ];
    for _ in 0..5 {
        msgs.push(msg(ModelRole::Assistant, "a"));
        msgs.push(msg(ModelRole::Tool, "t"));
    }
    let r = goal_reminder(&msgs).expect("reminder");
    assert!(r.contains("rename foo"));
    msgs.push(msg(ModelRole::Assistant, "done"));
    assert!(goal_reminder(&msgs).is_none());
    assert!(goal_reminder(&msgs[..4]).is_none());
}

#[test]
fn the_goal_reminder_carries_the_original_request_and_the_steering() {
    let msg = |role, content: &str, steered| ModelMessage {
        role,
        content: content.to_string(),
        extras: crate::model::MessageExtras {
            steered,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut msgs = vec![
        msg(ModelRole::System, "sys", false),
        msg(ModelRole::User, "build the api", false),
        msg(ModelRole::Assistant, "a", false),
        msg(ModelRole::Tool, "t", false),
        msg(ModelRole::User, "use sqlite", true),
    ];
    for _ in 0..5 {
        msgs.push(msg(ModelRole::Assistant, "a", false));
        msgs.push(msg(ModelRole::Tool, "t", false));
    }
    let reminder = goal_reminder(&msgs).expect("reminder");
    assert!(reminder.contains("build the api") && reminder.contains("use sqlite"));
}
