use super::*;
use crate::tool::ask::{ASK_TOOL, AskArgs};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

impl<M: Model + 'static> ReactLoop<M> {
    /// `ask`: show the user a question, pause until the answer arrives and return it.
    ///
    /// The loop emits a `Question` event and waits on the answer receiver, with no timeout:
    /// a person may take as long as they need (headless modes answer for the missing user).
    /// Interrupting the turn while the question is open resolves it as cancelled.
    pub(super) async fn handle_ask(
        &mut self,
        tool_call: ToolCall,
        shutdown_rx: &mut mpsc::Receiver<()>,
    ) -> Result<ToolResult, ReactError> {
        let args: AskArgs = serde_json::from_value(tool_call.args.clone())
            .map_err(|e| ReactError::Tool(format!("invalid {ASK_TOOL} arguments: {e}")))?;
        self.question_seq += 1;
        let id = format!("{}question-{}", self.approval_prefix, self.question_seq);
        let question = args
            .into_question(id.clone())
            .map_err(|e| ReactError::Tool(format!("invalid {ASK_TOOL} arguments: {e}")))?;

        // Check clarification memory to avoid over-asking
        let pattern_hash = Self::question_pattern_hash(&question);
        if let Some(cached_answer) = self.clarification_memory.get(&pattern_hash) {
            // Return the cached answer without asking the user
            let answer = Answer::text(id.clone(), cached_answer.clone());
            self.emit_event(Event::Answer(answer.clone()));
            let outcome =
                crate::tool::ask::outcome(&question, &answer).map_err(ReactError::Tool)?;
            let mut result = self.ok_tool_result(&tool_call, outcome.output).await;
            result.cancelled = outcome.cancelled;
            return Ok(result);
        }

        self.emit_tool_call(ToolCall {
            status: ToolCallStatus::Pending,
            ..tool_call.clone()
        })
        .await;
        self.emit_event(Event::Question(question.clone()));
        let answer = self.wait_for_answer(&id, shutdown_rx).await?;
        self.emit_event(Event::Answer(answer.clone()));

        // Store the answer in clarification memory if it's a concrete choice
        if let Some(answer_text) = &answer.answer
            && !answer_text.is_empty()
        {
            self.clarification_memory
                .insert(pattern_hash, answer_text.clone());
        }

        let outcome = crate::tool::ask::outcome(&question, &answer).map_err(ReactError::Tool)?;
        let mut result = self.ok_tool_result(&tool_call, outcome.output).await;
        result.cancelled = outcome.cancelled;
        Ok(result)
    }

    /// Compute a hash of the question pattern (question text + option labels) for memory lookup.
    fn question_pattern_hash(question: &crate::events::Question) -> u64 {
        let mut hasher = DefaultHasher::new();
        question.question.hash(&mut hasher);
        for opt in &question.options {
            opt.label.hash(&mut hasher);
        }
        hasher.finish()
    }

    /// Wait for the `Answer` to question `id`. Resolves as `unavailable` when no answer
    /// channel exists or it closed, and as `cancelled` (then `Interrupted`) on shutdown.
    pub(super) async fn wait_for_answer(
        &mut self,
        id: &str,
        shutdown_rx: &mut mpsc::Receiver<()>,
    ) -> Result<Answer, ReactError> {
        let Some(mut rx) = self.answer_rx.take() else {
            return Ok(Answer::unavailable(id));
        };
        let outcome = loop {
            tokio::select! {
                biased;
                _ = shutdown_rx.recv() => break Err(()),
                answer = rx.recv() => match answer {
                    Some(answer) if answer.id == id => break Ok(answer),
                    Some(_) => {}
                    None => break Ok(Answer::unavailable(id)),
                },
            }
        };
        self.answer_rx = Some(rx);
        match outcome {
            Ok(answer) => Ok(answer),
            Err(()) => {
                self.emit_event(Event::Answer(Answer::cancelled(id)));
                Err(ReactError::Interrupted)
            }
        }
    }

    /// Route answers to sub-agent questions (ids `<subagent>/…`) to that sub-agent;
    /// everything else still reaches this loop. Returns whether answers can reach
    /// sub-agents (false when this loop has no answer receiver, e.g. headless auto runs).
    pub(super) fn ensure_answer_router(&mut self) -> bool {
        if self.answer_router_started {
            return self.answer_rx.is_some();
        }
        self.answer_router_started = true;
        let Some(mut upstream) = self.answer_rx.take() else {
            return false;
        };
        let (tx, rx) = mpsc::channel(32);
        self.answer_rx = Some(rx);
        let routes = self.answer_routes.clone();
        tokio::spawn(async move {
            while let Some(answer) = upstream.recv().await {
                let child = answer
                    .id
                    .split_once('/')
                    .and_then(|(id, _)| routes.lock().unwrap().get(id).cloned());
                match child {
                    Some(child) => {
                        let _ = child.send(answer).await;
                    }
                    None => {
                        if tx.send(answer).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
        true
    }
}
