use super::*;

pub(super) fn tool_result_from_exec(
    tool_call: &ToolCall,
    exec: crate::tool::tool_trait::ToolExecutionResult,
    duration_ms: u64,
) -> ToolResult {
    ToolResult {
        id: tool_call.id.clone(),
        name: tool_call.name.clone(),
        args: tool_call.args.clone(),
        output: exec.output,
        ok: true,
        duration_ms,
        truncated: exec.truncated,
        exit_code: exec.exit_code,
        timed_out: exec.timed_out,
        cancelled: exec.cancelled,
        images: exec.images,
    }
}

/// Get current Unix timestamp in milliseconds.
pub(super) fn current_timestamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

impl<M: Model + 'static> ReactLoop<M> {
    /// Add a tool result to the conversation. If it does not fit under the
    /// hard cap, compact and retry, then truncate (dropping images) as a last resort.
    pub(super) async fn add_tool_result_message(
        &mut self,
        output: String,
        id: String,
        is_error: bool,
        images: Vec<crate::model::ImagePart>,
    ) -> Result<(), ReactError> {
        let Err(first) = self.conversation.add_tool_message_with_images(
            output.clone(),
            id.clone(),
            is_error,
            images.clone(),
        ) else {
            return Ok(());
        };
        if self.compaction_manager.is_some() {
            let _ = self.compact_with(CompactionTrigger::OverflowRecovery).await;
            if self
                .conversation
                .add_tool_message_with_images(output.clone(), id.clone(), is_error, images)
                .is_ok()
            {
                return Ok(());
            }
        }
        // Keep roughly half of the remaining room (4 bytes per token).
        let keep = (self.conversation.remaining_tokens() * 2).min(output.len());
        if keep < 200 {
            return Err(first.into());
        }
        let (clipped, _) = crate::tool::builtin::truncate_output(&output, keep);
        self.conversation
            .add_tool_message_with_status(clipped, id, is_error)?;
        Ok(())
    }

    /// Announce why a run or turn ended in an error. Sub-agents report through their own
    /// `subagent_error` event, and an interruption has its own event.
    pub(super) fn report_failure(&self, error: &ReactError) {
        if self.delegation_depth == 0 && !matches!(error, ReactError::Interrupted) {
            self.emit_event(Event::error(
                error.code().to_string(),
                error.report_message(),
            ));
        }
    }

    /// Get the todo list from the todo tool (if available).
    pub(super) fn get_todo_list(&self) -> Option<crate::tool::todo::TodoList> {
        self.tools.get("todo").and_then(|tool| {
            // Downcast to TodoTool to access the list
            tool.as_any()
                .downcast_ref::<crate::tool::todo::TodoTool>()
                .map(|todo_tool| todo_tool.list.clone())
        })
    }

    /// Take a git snapshot with the given description.
    ///
    /// Increments the event index and stores the snapshot metadata.
    /// Emits SnapshotProgress events for UI integration.
    pub(super) async fn take_snapshot(&mut self, description: &str) -> Result<(), ReactError> {
        let Some(store) = &self.snapshot_store else {
            return Ok(()); // Snapshots not enabled
        };

        let event_index = self.event_index;
        self.event_index += 1;

        // Emit progress event
        let progress = crate::events::SnapshotProgress {
            phase: "Creating snapshot".to_string(),
            percent: 0.0,
            elapsed_ms: self.start_time.elapsed().as_millis() as u64,
        };
        self.emit_ephemeral_event(Event::SnapshotProgress(progress));

        // Create the snapshot - release the lock before calling emit_log
        let snapshot_result = store.lock().unwrap().snapshot(description, event_index);

        match snapshot_result {
            Ok(snapshot_id) => {
                // Emit completion progress event
                let progress = crate::events::SnapshotProgress {
                    phase: "Snapshot created".to_string(),
                    percent: 100.0,
                    elapsed_ms: self.start_time.elapsed().as_millis() as u64,
                };
                self.emit_ephemeral_event(Event::SnapshotProgress(progress));

                // Log the snapshot creation
                self.emit_log(
                    LogLevel::Debug,
                    format!(
                        "Created snapshot: {} ({})",
                        &snapshot_id[..8.min(snapshot_id.len())],
                        description
                    ),
                )
                .await;

                Ok(())
            }
            Err(e) => {
                // Log but don't fail the loop if snapshot creation fails
                self.emit_log(LogLevel::Warn, format!("Failed to create snapshot: {}", e))
                    .await;
                Ok(())
            }
        }
    }

    /// Take a snapshot at a loop boundary (after each iteration).
    pub(super) async fn take_boundary_snapshot(&mut self) -> Result<(), ReactError> {
        self.take_snapshot("Loop boundary").await
    }

    /// Broadcast an event and append it to the session log (if any).
    pub(super) fn emit_event(&self, event: Event) {
        let event = self.scope_event(event);
        let _ = self.event_tx.send(event.clone());
        if let Some(session) = &self.session {
            let _ = session.lock().unwrap().log_event(event);
        }
    }

    pub(super) fn emit_ephemeral_event(&self, event: Event) {
        let _ = self.event_tx.send(self.scope_event(event));
    }

    fn scope_event(&self, event: Event) -> Event {
        if self.delegation_depth == 0
            || self.approval_prefix.is_empty()
            || matches!(
                &event,
                Event::ApprovalRequest(_)
                    | Event::Approval(_)
                    | Event::Question(_)
                    | Event::Answer(_)
            )
        {
            return event;
        }
        Event::SubAgentEvent(crate::events::SubAgentEvent {
            subagent_id: self.approval_prefix.trim_end_matches('/').to_string(),
            event: Box::new(event),
        })
    }

    pub(super) fn emit_model_delta(&mut self, event: Event) {
        if let Some(buffer) = &mut self.deferred_model_events {
            buffer.push(event);
        } else {
            self.emit_ephemeral_event(event);
        }
    }

    pub(super) fn flush_model_events(&mut self) {
        for event in self.deferred_model_events.take().unwrap_or_default() {
            self.emit_ephemeral_event(event);
        }
    }

    /// Emit a message event.
    pub(super) async fn emit_message(&mut self, msg: Message) {
        self.emit_event(Event::Message(msg));
    }

    /// Emit a tool call event.
    pub(super) async fn emit_tool_call(&mut self, call: ToolCall) {
        self.emit_event(Event::ToolCall(call));
    }

    /// Emit a live tool output chunk. Ephemeral: broadcast only, never session-logged.
    pub(super) fn emit_tool_output(&self, call: &ToolCall, seq: u64, chunk: String) {
        self.emit_ephemeral_event(Event::ToolOutput(crate::events::ToolOutput {
            id: call.id.clone(),
            name: call.name.clone(),
            seq,
            chunk,
            ts: current_timestamp(),
        }));
    }

    /// Emit a tool result event.
    pub(super) async fn emit_tool_result(&mut self, result: ToolResult) {
        self.emit_event(Event::ToolResult(result));
    }

    /// Record a sub-agent completion in the session log. The event itself was
    /// already sent to the UI by the sub-agent's task.
    pub(super) fn log_subagent_complete(&self, event: SubAgentComplete) {
        if let Some(session) = &self.session {
            let _ = session
                .lock()
                .unwrap()
                .log_event(Event::SubAgentComplete(event));
        }
    }

    /// Emit a sub-agent error event.
    pub(super) async fn emit_subagent_error(&mut self, event: SubAgentError) {
        self.emit_event(Event::SubAgentError(event));
    }

    /// Publish current status, including before the first user turn.
    pub async fn emit_status(&mut self) {
        let status = self.status_snapshot();
        self.emit_event(Event::Status(status));
    }

    pub(super) fn status_snapshot(&self) -> crate::events::Status {
        let context = self.context_breakdown();
        if let Some(snapshot) = &self.context_snapshot {
            *snapshot.write().unwrap_or_else(|e| e.into_inner()) = context.clone();
        }
        let cost_usd = if let Some(tracker) = &self.cost_tracker {
            tracker.spent_usd()
        } else {
            self.conversation.cost_estimate().total_cost_usd()
        };

        // Provider-reported totals once a call completed; the context
        // estimate before that so the first status isn't empty.
        let tokens_in = if self.tokens_in_total > 0 {
            self.tokens_in_total
        } else {
            self.conversation.estimated_tokens() as u64
        };

        self.reasoning_control.update_status(crate::events::Status {
            model: self.model.model_id().to_string(),
            tier: Some(self.conversation.tier()),
            tier_source: Some(self.recovery.tier_source),
            provider_configured: !self.model.model_id().is_empty(),
            tokens_in,
            cache_read_tokens: self.cache_read_tokens_total,
            tokens_out: self.tokens_out_total,
            context: Some(crate::events::ContextUsage {
                used_tokens: context.total_tokens,
                cap_tokens: context.context_cap_tokens,
            }),
            cost_usd,
            elapsed_ms: self.start_time.elapsed().as_millis() as u64,
            retries: self.retries,
            mode: self.policy.mode().as_str().to_string(),
            mcp: self.mcp_summary.clone(),
            reasoning: None,
        })
    }

    /// Emit an error event to the event stream.
    pub(super) async fn emit_error(&mut self, code: &str, message: &str) {
        self.emit_event(Event::error(code.to_string(), message.to_string()));
    }

    /// Emit a log event.
    pub(super) async fn emit_log(&mut self, level: crate::events::LogLevel, message: String) {
        self.emit_event(Event::Log(crate::events::Log { level, message }));
    }

    /// Log reproducibility metadata once, before the first model request.
    pub(super) fn emit_run_meta_once(&mut self) {
        if self.meta_emitted {
            return;
        }
        self.meta_emitted = true;
        let sha = |bytes: &[u8]| -> String {
            use sha2::{Digest, Sha256};
            Sha256::digest(bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect()
        };
        let specs = self.tools.specs();
        let params = &self.config.generation_params;
        let system = self
            .conversation
            .to_model_messages()
            .into_iter()
            .next()
            .map(|m| m.content)
            .unwrap_or_default();
        self.emit_event(Event::RunMeta(crate::events::RunMeta {
            okeanos_version: env!("CARGO_PKG_VERSION").to_string(),
            model: self.model.model_id().to_string(),
            tier: self.model.capabilities().tier.to_string(),
            system_prompt_sha256: sha(system.as_bytes()),
            tools_sha256: sha(serde_json::to_string(&specs).unwrap_or_default().as_bytes()),
            tool_count: specs.len(),
            permission_mode: self.policy.mode().as_str().to_string(),
            temperature: params.temperature,
            max_tokens: params.max_tokens,
            reasoning: params.reasoning.as_ref().map(ToString::to_string),
            ts: current_timestamp(),
        }));
    }
}
