use super::*;
use crate::harness::steering::SteerInbox;

impl<M: Model + 'static> ReactLoop<M> {
    /// Accept steering messages for the turn that starts now.
    pub(super) fn open_steering(&self) {
        if let Some(inbox) = &self.steer {
            inbox.open();
        }
    }

    /// The turn is over: stop accepting steering messages. Whatever was not delivered stays
    /// in the inbox for the caller ([`SteerInbox::take_unsent`]).
    pub(super) fn close_steering(&self) {
        if let Some(inbox) = &self.steer {
            inbox.close();
        }
    }

    /// Whether a steering message waits to be delivered. The model's reply must not end the
    /// turn while one does, so the user's message gets an answer.
    pub(super) fn steering_pending(&self) -> bool {
        self.steer.as_ref().is_some_and(SteerInbox::has_pending)
    }

    /// Append the waiting steering messages to the conversation as user messages.
    ///
    /// Called from `prepare_iteration` only, so a message never lands between a tool call
    /// and its result. Each message goes through the `UserPromptSubmit` hooks and `@file`
    /// expansion like a typed prompt (a message a hook blocks is dropped with a warning),
    /// counts against the context cap (compacting once if it does not fit), restarts stall
    /// detection, and is announced as a `message` event with `extras.steered`, which is also
    /// what the session log keeps for `--resume`. A message that cannot be added stays in
    /// the inbox and the turn ends with the cap error.
    pub(super) async fn inject_steering(&mut self) -> Result<(), ReactError> {
        let Some(inbox) = self.steer.clone() else {
            return Ok(());
        };
        while let Some(text) = inbox.front() {
            let hooked = match self.begin_prompt(text.clone()).await {
                Ok(prompt) => prompt,
                Err(reason) => {
                    inbox.pop();
                    self.emit_log(
                        LogLevel::Warn,
                        format!("Steering message blocked by hook: {reason}"),
                    )
                    .await;
                    continue;
                }
            };
            let content = self.expand_prompt(&hooked).await;
            if let Err(first) = self.conversation.add_steering_message(content.clone()) {
                let fitted = self.compaction_manager.is_some() && {
                    let _ = self.compact_with(CompactionTrigger::OverflowRecovery).await;
                    self.conversation.add_steering_message(content).is_ok()
                };
                if !fitted {
                    return Err(first.into());
                }
            }
            self.stall.reset();
            self.emit_message(Message {
                role: MessageRole::User,
                content: text,
                tool_calls: None,
                tool_call_id: None,
                ts: current_timestamp(),
                thinking: None,
                extras: crate::model::MessageExtras {
                    steered: true,
                    ..Default::default()
                },
            })
            .await;
            inbox.pop();
        }
        Ok(())
    }

    /// `run` has no caller to hand undelivered steering messages back to: say so.
    pub(super) async fn drop_unsent_steering(&mut self) {
        let Some(inbox) = self.steer.clone() else {
            return;
        };
        let unsent = inbox.take_unsent();
        if !unsent.is_empty() {
            self.emit_log(
                LogLevel::Warn,
                format!(
                    "{} steering message(s) arrived after the run ended and were not delivered",
                    unsent.len()
                ),
            )
            .await;
        }
    }
}
