use super::super::*;
use super::common::*;

/// Writes `content` to `path` (named `write` so the loop tracks the change).
struct FileWriteTool;

#[async_trait]
impl Tool for FileWriteTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("write", "write a file", json!({"type": "object"}))
    }

    async fn execute(&self, args: Value) -> Result<ToolExecutionResult, ToolError> {
        let path = args["path"].as_str().unwrap_or_default();
        std::fs::write(path, args["content"].as_str().unwrap_or_default())
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
        Ok(ToolExecutionResult::output("written"))
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

fn write_call(id: &str, dir: &std::path::Path, content: &str) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: "write".into(),
        args: json!({"path": dir.join("a.txt").to_string_lossy(), "content": content}),
        status: ToolCallStatus::Pending,
    }
}

/// A loop over a temp project whose `a.txt` ("good") passes verification
/// only while it contains "good".
fn verify_loop(
    model: MockModel,
    dir: &std::path::Path,
    verify: crate::config::VerifySection,
) -> ReactLoop<MockModel> {
    std::fs::write(dir.join("a.txt"), "good").unwrap();
    let mut tools = ToolRegistry::new();
    tools.register(FileWriteTool);
    let section = crate::config::VerifySection {
        command: Some(if cfg!(windows) {
            "findstr /C:good a.txt".into()
        } else {
            "grep -q good a.txt".into()
        }),
        tiers: Some(vec!["frontier".into()]),
        ..verify
    };
    make_loop(model, tools)
        .with_project_root(dir.to_path_buf())
        .with_snapshot_store(crate::snapshot::SnapshotStore::new(dir).unwrap())
        .with_verify(Some(&section))
}

fn checks_loop(
    model: MockModel,
    dir: &std::path::Path,
    checks: &[crate::config::CheckSection],
) -> ReactLoop<MockModel> {
    let mut tools = ToolRegistry::new();
    tools.register(FileWriteTool);
    tools.register(crate::tool::builtin::RunTool::new());
    make_loop(model, tools)
        .with_project_root(dir.to_path_buf())
        .with_checks(checks)
        .with_policy(Policy::new(vec!["run".into()]))
}

fn test_check(command: &str) -> crate::config::CheckSection {
    crate::config::CheckSection {
        name: "test".into(),
        command: command.into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn stop_checks_do_not_run_without_successful_file_changes() {
    let dir = tempfile::tempdir().unwrap();
    let model = MockModel::frontier("m");
    model.push_response(MockModel::text_response("done"));
    let marker = dir.path().join("marker");
    let check = test_check("echo ran > marker");
    let mut loop_ = checks_loop(model, dir.path(), &[check]);

    run_one(&mut loop_, "go").await.unwrap();

    assert!(!marker.exists());
}

#[tokio::test]
async fn stop_checks_require_process_permission() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("marker");
    let mut loop_ = checks_loop(
        MockModel::frontier("m"),
        dir.path(),
        &[test_check("echo ran > marker")],
    )
    .with_policy(Policy::default());
    loop_.recovery.changed_files.insert(dir.path().join("a.rs"));
    let (_tx, mut shutdown_rx) = mpsc::channel(1);

    let feedback = loop_.check_stop_feedback(&mut shutdown_rx).await.unwrap();

    assert!(feedback[0].contains("could not run"));
    assert!(!marker.exists());
}

#[tokio::test]
async fn failing_stop_check_continues_and_pass_adds_no_feedback() {
    let dir = tempfile::tempdir().unwrap();
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::tool_call_response("", vec![write_call("write-bad", dir.path(), "bad")]),
        MockModel::text_response("checking"),
        MockModel::tool_call_response("", vec![write_call("write-good", dir.path(), "good")]),
        MockModel::text_response("done"),
    ]);
    let check = crate::config::CheckSection {
        name: "content".into(),
        command: if cfg!(windows) {
            "findstr /C:good a.txt".into()
        } else {
            "grep -q good a.txt".into()
        },
        files: vec!["*.txt".into()],
        ..Default::default()
    };
    let mut loop_ = checks_loop(model, dir.path(), &[check]);

    assert_eq!(
        run_one(&mut loop_, "go").await.unwrap(),
        LoopDecision::Complete("done".into())
    );
    let user_messages: Vec<_> = loop_
        .conversation()
        .messages()
        .iter()
        .filter(|message| message.role == MessageRole::User)
        .map(|message| message.content.as_str())
        .collect();
    assert!(
        user_messages
            .iter()
            .any(|message| message.contains("[check: content]"))
    );
    assert_eq!(user_messages.first(), Some(&"go"));
    assert_eq!(user_messages.len(), 2);
}

#[tokio::test]
async fn stop_checks_block_at_most_three_rounds() {
    let dir = tempfile::tempdir().unwrap();
    let model = MockModel::frontier("m");
    let mut responses = vec![MockModel::tool_call_response(
        "",
        vec![write_call("write", dir.path(), "changed")],
    )];
    responses.extend((0..4).map(|_| MockModel::text_response("done")));
    model.push_responses(responses);
    let counter_command = if cfg!(windows) {
        "echo x>> count & exit /b 1"
    } else {
        "echo x >> count; exit 1"
    };
    let mut loop_ = checks_loop(model, dir.path(), &[test_check(counter_command)]);

    assert_eq!(
        run_one(&mut loop_, "go").await.unwrap(),
        LoopDecision::Complete("done".into())
    );
    let runs = std::fs::read_to_string(dir.path().join("count")).unwrap();
    assert_eq!(runs.lines().count(), 3);
}

#[tokio::test]
async fn stop_checks_report_timeouts_and_are_interruptible() {
    let dir = tempfile::tempdir().unwrap();
    let sleep = if cfg!(windows) {
        "ping -n 10 127.0.0.1 >nul"
    } else {
        "sleep 10"
    };
    let check = crate::config::CheckSection {
        timeout_secs: Some(1),
        ..test_check(sleep)
    };
    let mut loop_ = checks_loop(MockModel::frontier("m"), dir.path(), &[check]);
    loop_.recovery.changed_files.insert(dir.path().join("x.rs"));
    let (_tx, mut shutdown_rx) = mpsc::channel(1);
    let feedback = loop_.check_stop_feedback(&mut shutdown_rx).await.unwrap();
    assert!(feedback[0].contains("timed out"));

    let check = test_check(sleep);
    let mut loop_ = checks_loop(MockModel::frontier("m"), dir.path(), &[check]);
    loop_.recovery.changed_files.insert(dir.path().join("x.rs"));
    let (shutdown_tx, mut shutdown_rx) = mpsc::channel(1);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let _ = shutdown_tx.send(()).await;
    });
    let started = Instant::now();
    let result = loop_.check_stop_feedback(&mut shutdown_rx).await;
    assert!(matches!(result, Err(ReactError::Interrupted)));
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn repeated_verify_failures_roll_back_then_stop() {
    let dir = tempfile::tempdir().unwrap();
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::tool_call_response("", vec![write_call("1", dir.path(), "bad1")]),
        MockModel::tool_call_response("", vec![write_call("2", dir.path(), "bad2")]),
        MockModel::tool_call_response("", vec![write_call("3", dir.path(), "bad3")]),
        MockModel::tool_call_response("", vec![write_call("4", dir.path(), "bad4")]),
    ]);
    let mut loop_ = verify_loop(
        model,
        dir.path(),
        crate::config::VerifySection {
            on_fail: Some("retry".into()),
            retry_after: Some(2),
            max_rollbacks: Some(1),
            ..Default::default()
        },
    );

    let err = run_one(&mut loop_, "go").await.unwrap_err();
    assert!(matches!(err, ReactError::Stopped { .. }), "{err:?}");
    let msgs = tool_messages(&loop_);
    assert!(!msgs[0].contains("[rollback]"));
    assert!(msgs[1].contains("[rollback]"), "{}", msgs[1]);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "bad4"
    );
}

#[tokio::test]
async fn rollback_restores_last_good_state() {
    let dir = tempfile::tempdir().unwrap();
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::tool_call_response("", vec![write_call("1", dir.path(), "bad1")]),
        MockModel::tool_call_response("", vec![write_call("2", dir.path(), "bad2")]),
        MockModel::text_response("done"),
    ]);
    let mut loop_ = verify_loop(
        model,
        dir.path(),
        crate::config::VerifySection {
            on_fail: Some("retry".into()),
            retry_after: Some(2),
            ..Default::default()
        },
    );

    run_one(&mut loop_, "go").await.unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "good"
    );
}

#[tokio::test]
async fn candidates_keep_the_first_passing_edit() {
    let dir = tempfile::tempdir().unwrap();
    let model = MockModel::frontier("m");
    model.push_responses(vec![
        MockModel::tool_call_response("", vec![write_call("1", dir.path(), "bad")]),
        // candidate 1 fails, candidate 2 passes
        MockModel::tool_call_response("", vec![write_call("c1", dir.path(), "worse")]),
        MockModel::tool_call_response("", vec![write_call("c2", dir.path(), "good v2")]),
        MockModel::text_response("done"),
    ]);
    let mut loop_ = verify_loop(
        model,
        dir.path(),
        crate::config::VerifySection {
            retry_after: Some(1),
            candidates: Some(3),
            ..Default::default()
        },
    );

    run_one(&mut loop_, "go").await.unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "good v2"
    );
    let last_user = loop_
        .conversation()
        .messages()
        .iter()
        .rfind(|m| m.role == MessageRole::User)
        .unwrap();
    assert!(
        last_user.content.starts_with("[candidate]"),
        "{}",
        last_user.content
    );
}

#[tokio::test]
async fn mostly_invalid_calls_lower_the_tier_and_remember_it_after_two_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profiles.json");
    for session in 1..=2 {
        let model = MockModel::frontier("m");
        for i in 0..recovery::MIN_CALLS {
            model.push_response(MockModel::tool_call_response(
                "",
                vec![call(&i.to_string(), &format!("nope{i}"))],
            ));
        }
        model.push_response(MockModel::text_response("done"));
        let mut loop_ = make_loop(model, ToolRegistry::new());
        loop_.recovery.adaptive_tier = true;
        loop_.recovery.model_id = "m".into();
        loop_.recovery.profile_path = Some(profile.clone());

        run_one(&mut loop_, "go").await.unwrap();
        assert_eq!(loop_.conversation().tier(), ModelTier::Mid);
        assert_eq!(
            loop_.status_snapshot().tier_source,
            Some(crate::events::ModelTierSource::AdaptiveDowngrade)
        );
        assert_eq!(
            crate::model::profile::load_from(&profile, "m"),
            (session == 2).then_some(ModelTier::Mid)
        );
    }
}

#[tokio::test]
async fn explicit_tier_is_never_adjusted() {
    let model = MockModel::frontier("m");
    for i in 0..recovery::MIN_CALLS {
        model.push_response(MockModel::tool_call_response(
            "",
            vec![call(&i.to_string(), &format!("nope{i}"))],
        ));
    }
    model.push_response(MockModel::text_response("done"));
    let mut loop_ = make_loop(model, ToolRegistry::new());

    run_one(&mut loop_, "go").await.unwrap();
    assert_eq!(loop_.conversation().tier(), ModelTier::Frontier);
}
