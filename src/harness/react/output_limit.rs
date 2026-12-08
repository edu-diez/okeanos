//! Recovery from replies cut off by the output-token limit, and from empty replies.
//!
//! A cut-off reply must never be executed partially or silently retried unchanged: the model
//! is told what happened and how to work in smaller steps, the output budget is raised when
//! the model's declared limit allows it, and repeated cut-offs that cannot be helped stop the
//! turn with an actionable error.

use super::*;

/// Consecutive cut-off replies (with no higher budget available) before the turn stops.
const TRUNCATION_STOP: u32 = 3;
/// Upper bound for automatic budget increases.
const ESCALATION_CEILING: usize = 32_768;
/// Context tokens kept free when raising the output budget.
const CONTEXT_MARGIN: usize = 1_024;

#[derive(Debug, Default)]
pub(super) struct OutputGuard {
    /// Consecutive cut-off replies in this turn.
    truncated: u32,
    /// An empty reply was already answered with a nudge this turn.
    empty_nudged: bool,
    /// Raised output budget for the current model.
    budget: Option<usize>,
    /// Verdict for the latest reply.
    last: OutputVerdict,
}

impl OutputGuard {
    pub(super) fn reset_turn(&mut self) {
        self.truncated = 0;
        self.empty_nudged = false;
        self.last = OutputVerdict::Complete;
    }

    pub(super) fn reset_model(&mut self) {
        *self = Self::default();
    }

    pub(super) fn budget(&self) -> Option<usize> {
        self.budget
    }

    pub(super) fn last(&self) -> &OutputVerdict {
        &self.last
    }
}

/// Outcome of checking the latest reply against the output limit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) enum OutputVerdict {
    #[default]
    Complete,
    /// Cut off; `limit` is the budget that was hit, `raised` the new one if any.
    Truncated {
        limit: Option<usize>,
        raised: Option<usize>,
    },
    /// Cut off too often to keep going.
    Stop(String),
}

/// What was lost when a reply was cut off.
pub(super) enum CutOff<'a> {
    ToolCall(&'a str),
    PartialText,
    Nothing,
}

/// Replace the arguments of tool calls cut off mid-JSON with `{}` so the stored message
/// stays valid for every provider, and return their positions.
pub(super) fn mark_cut_tool_calls(calls: &mut Option<Vec<ToolCall>>) -> Vec<usize> {
    let Some(calls) = calls else {
        return Vec::new();
    };
    calls
        .iter_mut()
        .enumerate()
        .filter(|(_, call)| !call.args.is_object())
        .map(|(i, call)| {
            call.args = serde_json::json!({});
            i
        })
        .collect()
}

/// Continue the loop after acting on a reply, unless the reply ended the turn.
pub(super) fn continue_unless_stopped(verdict: &OutputVerdict) -> Result<LoopDecision, ReactError> {
    match verdict {
        OutputVerdict::Stop(reason) => Err(ReactError::Stopped {
            reason: reason.clone(),
        }),
        _ => Ok(LoopDecision::Continue),
    }
}

impl<M: Model + 'static> ReactLoop<M> {
    /// Output-token limit the next request uses, if known.
    pub(super) fn output_limit(&self) -> Option<usize> {
        self.output_guard
            .budget()
            .or(self.config.generation_params.max_tokens)
            .or_else(|| {
                let max = self.model.capabilities().max_output;
                (max > 0).then_some(max)
            })
    }

    /// Account for the reply just received: raise the budget when the model allows it and
    /// decide whether the turn can continue.
    pub(super) async fn observe_output_limit(&mut self) -> OutputVerdict {
        let verdict = self.judge_output_limit().await;
        self.output_guard.last = verdict.clone();
        verdict
    }

    async fn judge_output_limit(&mut self) -> OutputVerdict {
        if !self.last_truncated {
            self.output_guard.truncated = 0;
            return OutputVerdict::Complete;
        }
        self.output_guard.truncated += 1;
        let limit = self.output_limit();
        let raised = limit.and_then(|current| {
            let room = self
                .conversation
                .cap()
                .max_tokens
                .saturating_sub(self.conversation.estimated_tokens() + CONTEXT_MARGIN);
            let next = current
                .saturating_mul(2)
                .min(self.model.capabilities().max_output)
                .min(ESCALATION_CEILING)
                .min(room);
            (next > current).then_some(next)
        });
        let hit = describe_limit(limit);
        match raised {
            Some(next) => {
                self.output_guard.budget = Some(next);
                self.emit_log(
                    LogLevel::Warn,
                    format!("Model reply was cut off at {hit}; raising it to {next} tokens."),
                )
                .await;
            }
            None if self.output_guard.truncated >= TRUNCATION_STOP => {
                return OutputVerdict::Stop(format!(
                    "the model's replies were cut off at {hit} {} times in a row. Raise the \
                     limit with `max_output` under [models.\"{}\"] or --max-tokens, or use a \
                     model with a larger output limit",
                    self.output_guard.truncated,
                    self.model.model_id()
                ));
            }
            None => {
                self.emit_log(
                    LogLevel::Warn,
                    format!(
                        "Model reply was cut off at {hit}; asking it to continue in smaller steps."
                    ),
                )
                .await;
            }
        }
        OutputVerdict::Truncated { limit, raised }
    }

    /// Tell the model its reply was cut off and how to proceed.
    pub(super) fn truncation_notice(&self, verdict: &OutputVerdict, cut: CutOff<'_>) -> String {
        let limit = match verdict {
            OutputVerdict::Truncated { limit, .. } => *limit,
            _ => self.output_limit(),
        };
        let mut notice = format!(
            "Your previous reply hit {} and was cut off. ",
            describe_limit(limit)
        );
        notice.push_str(&match cut {
            CutOff::ToolCall(name) => format!(
                "The `{name}` call was incomplete, so it was NOT executed and nothing changed. "
            ),
            CutOff::PartialText => "Continue exactly where it stopped. ".to_string(),
            CutOff::Nothing => {
                "It ended before any answer or tool call, so nothing was done. ".to_string()
            }
        });
        notice.push_str(
            "Keep each reply and tool call small: think briefly, then act. Write a long file \
             in parts: call `edit` with an empty `old_str` to create the file with its first \
             part, then call it again the same way to append each further part.",
        );
        notice
    }

    /// Add harness feedback for the model; shown to the user as a log line.
    pub(super) async fn add_model_feedback(
        &mut self,
        notice: String,
        log: &str,
    ) -> Result<(), ReactError> {
        self.conversation
            .add_user_message(notice)
            .context("failed to add model feedback")?;
        self.emit_log(LogLevel::Debug, log.to_string()).await;
        Ok(())
    }

    /// Decide on a reply that made no tool call. Cut-off and empty replies get feedback and
    /// another iteration instead of ending (or silently repeating) the turn.
    pub(super) async fn finish_without_tools(
        &mut self,
        content: &str,
        verdict: &OutputVerdict,
    ) -> Result<LoopDecision, ReactError> {
        if let OutputVerdict::Stop(reason) = verdict {
            return Err(ReactError::Stopped {
                reason: reason.clone(),
            });
        }
        if matches!(verdict, OutputVerdict::Truncated { .. }) {
            let cut = if content.trim().is_empty() {
                CutOff::Nothing
            } else {
                CutOff::PartialText
            };
            let notice = self.truncation_notice(verdict, cut);
            self.add_model_feedback(notice, "[output-limit] asked the model to continue")
                .await?;
            return Ok(LoopDecision::Continue);
        }
        if content.trim().is_empty() && !self.output_guard.empty_nudged {
            self.output_guard.empty_nudged = true;
            self.add_model_feedback(
                "Your previous reply was empty. Answer the user, or call a tool to make \
                 progress on the task."
                    .to_string(),
                "[empty-reply] asked the model for an answer",
            )
            .await?;
            return Ok(LoopDecision::Continue);
        }
        Ok(LoopDecision::Complete(content.to_string()))
    }

    /// Record an error result for each native tool call that was cut off.
    pub(super) async fn reject_cut_tool_calls(
        &mut self,
        calls: Vec<ToolCall>,
        verdict: &OutputVerdict,
    ) -> Result<(), ReactError> {
        for call in calls {
            let notice = self.truncation_notice(verdict, CutOff::ToolCall(&call.name));
            let result = self.error_tool_result(&call, notice).await;
            self.record_tool_result(result).await?;
        }
        Ok(())
    }
}

fn describe_limit(limit: Option<usize>) -> String {
    limit.map_or_else(
        || "the output limit".to_string(),
        |n| format!("the {n}-token output limit"),
    )
}
