use super::super::*;

use super::super::prompt::goal_reminder;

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
