use super::output_limit::{CutOff, OutputVerdict, continue_unless_stopped};
use super::*;

impl<M: Model + 'static> ReactLoop<M> {
    /// Execute text-based tool calls with fallback support.
    ///
    /// On malformed/failed tool calls, retries with a simpler prompt and
    /// reduced tool set up to `fallback.max_retries_per_turn` times
    /// (hard retry cap per turn). If still failing, emits an error event and
    /// skips the turn (returns `Continue`) rather than aborting the loop.
    pub(super) async fn execute_text_tool_calls(
        &mut self,
        content: &str,
        shutdown_rx: &mut mpsc::Receiver<()>,
    ) -> Result<LoopDecision, ReactError> {
        // When fallback is disabled, a single attempt is made and errors
        // propagate immediately (preserving the validate-before-execute
        // security property without retry).
        if !self.config.fallback.enabled {
            return self
                .execute_text_tool_calls_once(content, shutdown_rx, None)
                .await;
        }

        let max_fallback = self.config.fallback.max_retries_per_turn;

        for attempt in 0..=max_fallback {
            let is_fallback = attempt > 0;

            // On fallback attempts, re-call the model with a simpler prompt
            // to get a fresh response that is more likely to be valid.
            let current_content = if is_fallback {
                self.emit_log(
                    LogLevel::Warn,
                    format!(
                        "Fallback attempt {}/{}: retrying with simpler prompt and reduced tool set",
                        attempt, max_fallback
                    ),
                )
                .await;

                let simpler_messages = self.build_simpler_model_messages();
                let simpler_response = self.call_model(&simpler_messages, shutdown_rx).await?;
                self.observe_output_limit().await;

                if self
                    .collect_reports_before_completion(&simpler_response, shutdown_rx)
                    .await?
                {
                    return Ok(LoopDecision::Continue);
                }
                self.flush_model_events();

                // Add assistant message from fallback attempt.
                self.conversation
                    .add_assistant_message_with(
                        simpler_response.content.clone(),
                        simpler_response.tool_calls.clone(),
                        simpler_response.thinking.clone(),
                        crate::model::MessageExtras {
                            reasoning: simpler_response.reasoning.clone(),
                            ..Default::default()
                        },
                    )
                    .context("failed to add fallback assistant message")?;
                self.emit_message(Message {
                    role: MessageRole::Assistant,
                    content: simpler_response.content.clone(),
                    tool_calls: simpler_response.tool_calls.clone(),
                    tool_call_id: None,
                    ts: current_timestamp(),
                    thinking: simpler_response.thinking.clone(),
                    extras: crate::model::MessageExtras {
                        reasoning: simpler_response.reasoning.clone(),
                        ..Default::default()
                    },
                })
                .await;

                // Handle native tool calls from fallback response (defensive;
                // non-tool-calling models should not produce these).
                if let Some(tool_calls) = simpler_response.tool_calls
                    && !tool_calls.is_empty()
                {
                    self.run_tool_calls(tool_calls, shutdown_rx).await?;
                    return Ok(LoopDecision::Continue);
                }

                simpler_response.content
            } else {
                content.to_string()
            };

            let tool_filter = if is_fallback {
                Some(self.config.fallback.reduced_tool_set.clone())
            } else {
                None
            };

            let result = self
                .execute_text_tool_calls_once(&current_content, shutdown_rx, tool_filter.as_deref())
                .await;

            match result {
                Ok(decision) => return Ok(decision),
                Err(ReactError::Tool(_)) if is_fallback && attempt == max_fallback => {
                    // Hard retry cap reached: emit error and skip turn.
                    self.emit_log(
                        LogLevel::Error,
                        format!(
                            "Fallback exhausted after {} attempts; skipping turn.",
                            max_fallback
                        ),
                    )
                    .await;
                    self.emit_error(
                        "tool_fallback_exhausted",
                        "Tool call failed after fallback; turn skipped.",
                    )
                    .await;
                    return Ok(LoopDecision::Continue);
                }
                Err(ReactError::Tool(_)) => {
                    // Try next fallback attempt.
                    continue;
                }
                Err(e) => return Err(e),
            }
        }

        Ok(LoopDecision::Continue)
    }

    /// Single attempt at text-based tool calling.
    ///
    /// When `tool_filter` is `Some`, only the named tools are advertised to
    /// the model and validated against (reduced tool set for fallback).
    pub(super) async fn execute_text_tool_calls_once(
        &mut self,
        content: &str,
        shutdown_rx: &mut mpsc::Receiver<()>,
        tool_filter: Option<&[String]>,
    ) -> Result<LoopDecision, ReactError> {
        let result = self
            .parse_and_run_text_tool_calls(content, shutdown_rx, tool_filter)
            .await;
        if let Err(ReactError::Tool(msg)) = &result {
            self.note_invalid_call("text-tool-call", msg).await;
            let feedback = format!(
                "Tool call rejected before execution: {msg}. Correct the call using the \
                 advertised tool schema; do not repeat the same invalid arguments."
            );
            self.add_model_feedback(feedback, "[invalid-call] sent validation feedback")
                .await?;
        }
        result
    }

    pub(super) async fn parse_and_run_text_tool_calls(
        &mut self,
        content: &str,
        shutdown_rx: &mut mpsc::Receiver<()>,
        tool_filter: Option<&[String]>,
    ) -> Result<LoopDecision, ReactError> {
        // A reply cut off inside a tool call must not be "repaired" by the lenient parser and
        // executed with partial arguments: run only the complete calls before it.
        let verdict = self.output_guard.last().clone();
        let cut = (verdict != OutputVerdict::Complete)
            .then(|| TextToolParser::split_unclosed(content))
            .flatten();
        let complete = cut.as_ref().map_or(content, |(done, _)| *done);

        let mut calls = match TextToolParser::parse(complete) {
            Ok(calls) => calls,
            Err(TextToolError::NoToolCalls) => Vec::new(),
            Err(e) => return Err(ReactError::Tool(format!("text tool call failed: {e}"))),
        };
        for call in &mut calls {
            if self.config.fallback.normalize_tool_calls {
                self.tools.canonicalize(&mut call.name, &mut call.args);
            }
        }
        if !calls.is_empty() {
            let validated = match tool_filter {
                Some(names) => {
                    let specs = self.tools.filtered_specs(names);
                    TextToolParser::validate_against_specs(&calls, &specs)
                        .map_err(|e| ReactError::Tool(format!("text tool call failed: {e}")))?
                }
                None => TextToolParser::validate(&calls, &self.tools)
                    .map_err(|e| ReactError::Tool(format!("text tool call failed: {e}")))?,
            };

            for (i, call) in validated.into_iter().enumerate() {
                let tool_call = ToolCall {
                    id: format!("text-call-{}-{}", self.iteration, i),
                    name: call.name,
                    args: call.args,
                    status: ToolCallStatus::Pending,
                };
                let result = self.execute_tool_or_error(tool_call, shutdown_rx).await?;
                self.record_tool_result(result).await?;
            }
        }

        if let Some((_, name)) = cut {
            if let OutputVerdict::Stop(reason) = &verdict {
                return Err(ReactError::Stopped {
                    reason: reason.clone(),
                });
            }
            let name = name.unwrap_or_else(|| "tool".to_string());
            let notice = self.truncation_notice(&verdict, CutOff::ToolCall(&name));
            self.add_model_feedback(notice, "[output-limit] rejected a cut-off tool call")
                .await?;
            return Ok(LoopDecision::Continue);
        }
        if calls.is_empty() {
            return self.finish_without_tools(content, &verdict).await;
        }
        continue_unless_stopped(&verdict)
    }
}
