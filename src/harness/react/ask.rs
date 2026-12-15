use super::*;
use crate::events::AnswerStatus;
use crate::tool::ask::{ASK_TOOL, AskArgs};

/// Normalized structural key for session clarification memory (avoids hash collisions and
/// `allow_free_text` mismatches).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct ClarificationKey {
    question: String,
    options: Vec<String>,
    allow_free_text: bool,
}

impl ClarificationKey {
    fn from_question(question: &crate::events::Question) -> Self {
        let normalize = |s: &str| {
            s.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_lowercase()
        };
        Self {
            question: normalize(&question.question),
            options: question
                .options
                .iter()
                .map(|o| normalize(&o.label))
                .collect(),
            allow_free_text: question.allow_free_text,
        }
    }
}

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

        // Check clarification memory to avoid over-asking identical non-generic questions.
        let key = ClarificationKey::from_question(&question);
        if let Some(cached_answer) = self.clarification_memory.get(&key).cloned() {
            let answer = Answer::text(id.clone(), cached_answer);
            if let Ok(outcome) = crate::tool::ask::outcome(&question, &answer) {
                self.emit_tool_call(ToolCall {
                    status: ToolCallStatus::Pending,
                    ..tool_call.clone()
                })
                .await;
                let mut result = self.ok_tool_result(&tool_call, outcome.output).await;
                result.cancelled = outcome.cancelled;
                return Ok(result);
            }
            // Cached value is no longer valid for this question; evict and ask normally.
            self.clarification_memory.remove(&key);
        }

        self.emit_tool_call(ToolCall {
            status: ToolCallStatus::Pending,
            ..tool_call.clone()
        })
        .await;
        self.emit_event(Event::Question(question.clone()));
        let answer = self.wait_for_answer(&id, shutdown_rx).await?;
        self.emit_event(Event::Answer(answer.clone()));

        // Validate and resolve before caching so invalid, cancelled, or unavailable answers
        // are never stored, and option-only answers cache their resolved option label.
        let outcome = crate::tool::ask::outcome(&question, &answer).map_err(ReactError::Tool)?;
        if answer.status == AnswerStatus::Answered
            && !Self::is_generic_confirmation(&question)
            && let Ok((resolved, _)) = crate::tool::ask::resolve(&question, &answer)
            && !resolved.is_empty()
        {
            self.clarification_memory.insert(key, resolved);
        }

        let mut result = self.ok_tool_result(&tool_call, outcome.output).await;
        result.cancelled = outcome.cancelled;
        Ok(result)
    }

    /// Detect generic context-dependent confirmation prompts (e.g. "Continue?" / Yes-No)
    /// that must not be silently auto-answered on subsequent calls.
    fn is_generic_confirmation(question: &crate::events::Question) -> bool {
        if question.options.len() == 2 {
            let labels: Vec<String> = question
                .options
                .iter()
                .map(|o| o.label.trim().to_ascii_lowercase())
                .collect();
            let is_binary_pair = |a: &str, b: &str| {
                (labels[0] == a && labels[1] == b) || (labels[0] == b && labels[1] == a)
            };
            if is_binary_pair("yes", "no")
                || is_binary_pair("continue", "cancel")
                || is_binary_pair("proceed", "cancel")
                || is_binary_pair("proceed", "abort")
                || is_binary_pair("confirm", "cancel")
                || is_binary_pair("ok", "cancel")
            {
                return true;
            }
        }
        let q = question.question.trim().to_ascii_lowercase();
        matches!(
            q.trim_end_matches('?').trim(),
            "continue" | "proceed" | "confirm" | "are you sure" | "should i continue"
        )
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
