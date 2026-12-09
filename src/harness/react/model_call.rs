use super::*;

/// Timing of one successful model attempt.
pub(super) struct CallTiming {
    pub(super) attempt: usize,
    pub(super) ttft_ms: Option<u64>,
    pub(super) total_ms: u64,
    pub(super) usage_estimated: bool,
    pub(super) stop_reason: &'static str,
}

impl<M: Model + 'static> ReactLoop<M> {
    /// Call the model with the current conversation, with bounded retries and
    /// exponential backoff on retryable provider errors (429/503).
    ///
    /// Permanent errors (auth failure, invalid request, missing capability,
    /// model not found, context length) are returned immediately without
    /// retry. Every retry attempt is logged as an event.
    ///
    /// This method uses streaming and is interruptible via the shutdown receiver.
    /// If the shutdown signal is received, the in-flight request is aborted and
    /// `ReactError::Interrupted` is returned.
    pub(super) async fn call_model(
        &mut self,
        messages: &[ModelMessage],
        shutdown_rx: &mut mpsc::Receiver<()>,
    ) -> Result<ModelResponse, ReactError> {
        let mut attempt = 0usize;
        let mut compacted = false;
        let mut messages = messages.to_vec();
        self.last_truncated = false;

        // Pass native tool specs only when the model supports native function calling.
        // Models without native FC use text-based parsing via the system prompt snippet.
        let native_tools = if self.model.capabilities().tool_calling {
            Some(if self.native_call_fallback() {
                self.tools
                    .filtered_specs(&self.config.fallback.reduced_tool_set)
            } else {
                self.tools.specs()
            })
        } else {
            None
        };

        'attempt: loop {
            let attempt_start = Instant::now();
            let attempt_no = attempt;
            let mut generation_params = self.config.generation_params.clone();
            generation_params.reasoning = self.reasoning_control.current();
            if let Some(budget) = self.output_guard.budget() {
                generation_params.max_tokens = Some(budget);
            }
            // Get a streaming response from the model
            let stream_result = tokio::select! {
                biased;
                result = self.model.stream(
                    &messages,
                    &generation_params,
                    native_tools.as_deref(),
                ) => result,
                _ = shutdown_rx.recv() => {
                    // Interrupt signal received - abort the request
                    self.emit_log(
                        LogLevel::Warn,
                        "Model generation interrupted by user".to_string(),
                    )
                    .await;
                    self.emit_interrupted(false).await;
                    return Err(ReactError::Interrupted);
                }
            };

            let mut stream = match stream_result {
                Ok(s) => s,
                Err(error) => {
                    let total = attempt_start.elapsed();
                    let retry = self
                        .recover_from_model_error(
                            &error,
                            &mut attempt,
                            &mut compacted,
                            &mut messages,
                            shutdown_rx,
                        )
                        .await?;
                    self.emit_failed_call(attempt_no, total, None, &error, retry);
                    if retry {
                        continue 'attempt;
                    }
                    return Err(ReactError::Model(error));
                }
            };

            // Consume the stream, emitting Token events and building the response
            let mut ttft_ms: Option<u64> = None;
            let mut content = String::new();
            let mut tool_calls: Option<Vec<ToolCall>> = None;
            let mut thinking: Option<String> = None;
            let mut reasoning: Vec<crate::model::ReasoningBlock> = Vec::new();
            let mut usage: Option<crate::model::Usage> = None;
            let mut finished = false;

            while !finished {
                let chunk_result = tokio::select! {
                    biased;
                    chunk = stream.next() => chunk,
                    _ = shutdown_rx.recv() => {
                        // Interrupt signal received during streaming
                        self.emit_log(
                            LogLevel::Warn,
                            "Model generation interrupted by user".to_string(),
                        )
                        .await;
                        self.emit_interrupted(false).await;
                        return Err(ReactError::Interrupted);
                    }
                };

                match chunk_result {
                    Some(Ok(chunk)) => {
                        if ttft_ms.is_none()
                            && (!chunk.delta.is_empty()
                                || chunk.thinking.is_some()
                                || chunk.tool_calls.is_some())
                        {
                            ttft_ms = Some(attempt_start.elapsed().as_millis() as u64);
                        }
                        // Emit token delta event for TUI streaming render
                        if !chunk.delta.is_empty() {
                            let token_event = crate::events::Event::token(
                                chunk.delta.clone(),
                                current_timestamp(),
                            );
                            let _ = self.event_tx.send(token_event.clone());
                            if let Some(session) = &self.session {
                                let _ = session.lock().unwrap().log_event(token_event);
                            }
                            content.push_str(&chunk.delta);
                        }

                        if let Some(tc) = chunk.tool_calls {
                            tool_calls.get_or_insert_with(Vec::new).extend(tc);
                        }
                        if let Some(th) = chunk.thinking {
                            thinking.get_or_insert_with(String::new).push_str(&th);
                            // Emit thinking event for TUI/headless parity
                            let thinking_event =
                                crate::events::Event::thinking(th, current_timestamp());
                            let _ = self.event_tx.send(thinking_event.clone());
                            if let Some(session) = &self.session {
                                let _ = session.lock().unwrap().log_event(thinking_event);
                            }
                        }
                        reasoning.extend(chunk.reasoning);
                        if chunk.usage.is_some() {
                            usage = chunk.usage;
                        }
                        if chunk.truncated {
                            self.last_truncated = true;
                        }
                        if chunk.finished {
                            finished = true;
                        }
                    }
                    Some(Err(e)) => {
                        // Only safe to restart when no tool call has been
                        // observed: partial text is simply discarded.
                        let total = attempt_start.elapsed();
                        let retry = tool_calls.is_none()
                            && self
                                .recover_from_model_error(
                                    &e,
                                    &mut attempt,
                                    &mut compacted,
                                    &mut messages,
                                    shutdown_rx,
                                )
                                .await?;
                        self.emit_failed_call(attempt_no, total, ttft_ms, &e, retry);
                        if retry {
                            continue 'attempt;
                        }
                        return Err(ReactError::Model(e));
                    }
                    None => finished = true,
                }
            }

            // Providers that don't report usage fall back to an estimate.
            let usage_estimated = usage.is_none();
            let usage = usage.unwrap_or_else(|| {
                let counter = crate::context::tokens::TokenCounter;
                let prompt_tokens: usize = messages.iter().map(|m| counter.count(&m.content)).sum();
                let completion_tokens = counter.count(&content);
                crate::model::Usage {
                    prompt_tokens,
                    completion_tokens,
                    total_tokens: prompt_tokens + completion_tokens,
                    ..Default::default()
                }
            });

            self.last_call = Some(CallTiming {
                attempt: attempt_no,
                ttft_ms,
                total_ms: attempt_start.elapsed().as_millis() as u64,
                usage_estimated,
                stop_reason: if self.last_truncated {
                    "length"
                } else if tool_calls.is_some() {
                    "tool_use"
                } else {
                    "end_turn"
                },
            });

            return Ok(ModelResponse {
                content,
                tool_calls,
                thinking,
                reasoning,
                usage: Some(usage),
            });
        }
    }

    /// Log a failed model attempt (before any retry backoff has elapsed).
    pub(super) fn emit_failed_call(
        &self,
        attempt: usize,
        total: Duration,
        ttft_ms: Option<u64>,
        error: &ModelError,
        retried: bool,
    ) {
        self.emit_event(Event::ModelCall(crate::events::ModelCall {
            iteration: self.iteration,
            attempt,
            model: self.model.model_id().to_string(),
            ttft_ms,
            total_ms: total.as_millis() as u64,
            usage: None,
            usage_estimated: false,
            cost_usd: None,
            stop_reason: None,
            error: Some(error.to_string()),
            retried,
            retry_limit: (retried && !matches!(error, ModelError::ContextLengthExceeded(_)))
                .then_some(self.config.retry_policy.max_retries),
            ts: current_timestamp(),
        }));
    }

    /// Decide whether a failed model call can be retried, performing the
    /// recovery step (interruptible backoff, or emergency compaction on
    /// context overflow). Returns `true` if the caller should retry.
    pub(super) async fn recover_from_model_error(
        &mut self,
        error: &ModelError,
        attempt: &mut usize,
        compacted: &mut bool,
        messages: &mut Vec<ModelMessage>,
        shutdown_rx: &mut mpsc::Receiver<()>,
    ) -> Result<bool, ReactError> {
        if matches!(error, ModelError::ContextLengthExceeded(_)) {
            if *compacted || self.compaction_manager.is_none() {
                return Ok(false);
            }
            *compacted = true;
            self.emit_log(
                LogLevel::Warn,
                format!("Context length exceeded; compacting and retrying: {error}"),
            )
            .await;
            if matches!(
                self.compact_with(CompactionTrigger::OverflowRecovery).await,
                Ok(Some(_))
            ) {
                *messages = self.build_model_messages();
                self.refresh_context_snapshot_for(messages);
                return Ok(true);
            }
            return Ok(false);
        }

        let retry_policy = self.config.retry_policy.clone();
        if retry_policy.classify(error) != RetryDecision::Retry
            || *attempt >= retry_policy.max_retries
        {
            return Ok(false);
        }

        self.retries += 1;
        let backoff = retry_policy.backoff_for_attempt(*attempt, Some(error));
        self.emit_log(
            LogLevel::Warn,
            format!(
                "Provider error (attempt {}/{}), retrying in {:?}: {}",
                *attempt + 1,
                retry_policy.max_retries,
                backoff,
                error
            ),
        )
        .await;

        tokio::select! {
            biased;
            _ = tokio::time::sleep(backoff) => {}
            _ = shutdown_rx.recv() => {
                self.emit_interrupted(false).await;
                return Err(ReactError::Interrupted);
            }
        }
        *attempt += 1;
        Ok(true)
    }
}
