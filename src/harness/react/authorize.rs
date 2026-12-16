use super::*;

impl<M: Model + 'static> ReactLoop<M> {
    /// Run the shared gate (PreToolUse hooks + permission policy) for a call and
    /// obtain approval when it is required. Hook-rewritten arguments are
    /// written back into `tool_call`.
    ///
    /// A call the policy or the user refused is not asked about again in the same
    /// turn: the model gets the refusal back at once, and an identical retry that
    /// keeps coming back stops the loop.
    pub(super) async fn authorize(
        &mut self,
        tool_call: &mut ToolCall,
        spec: &crate::tool::tool_trait::ToolSpec,
    ) -> Result<(), ReactError> {
        let sig = call_signature(&tool_call.name, &tool_call.args);
        if self.stall.refusals(sig) > 0 {
            let count = self.stall.note_refusal(sig);
            if count >= REFUSAL_STOP {
                return Err(ReactError::Stopped {
                    reason: format!(
                        "`{}` was refused {count} times with the same arguments; \
                         stopping instead of asking again",
                        tool_call.name
                    ),
                });
            }
            return Err(ReactError::Tool(format!(
                "permission denied: `{}` with these arguments was already refused in this turn \
                 and will not be asked again. Do not retry it unchanged: take a different \
                 approach, or ask the user.",
                tool_call.name
            )));
        }
        let result = self.decide(tool_call, spec).await;
        if matches!(&result, Err(ReactError::Tool(msg)) if msg.starts_with("permission denied")) {
            self.stall.note_refusal(sig);
        }
        result
    }

    /// Hooks, then the permission policy, then approval when required.
    async fn decide(
        &mut self,
        tool_call: &mut ToolCall,
        spec: &crate::tool::tool_trait::ToolSpec,
    ) -> Result<(), ReactError> {
        let outcome = crate::harness::gate::evaluate(
            &self.policy,
            &self.hooks,
            &tool_call.name,
            spec,
            tool_call.args.clone(),
        )
        .await;
        tool_call.args = outcome.args;

        // A denied call changes nothing, so only calls that may run get a preview.
        let diff = match outcome.verdict {
            GateVerdict::Deny(_) => None,
            _ => self.preview_diff(tool_call).await,
        };

        match outcome.verdict {
            GateVerdict::Allow => {
                self.emit_diff(tool_call, diff);
                Ok(())
            }
            GateVerdict::Deny(reason) => {
                Err(ReactError::Tool(format!("permission denied: {reason}")))
            }
            GateVerdict::Ask => {
                // Emit approval request and pause the loop until a decision arrives.
                let approval_id = format!(
                    "{}approval-{}-{}",
                    self.approval_prefix, self.iteration, tool_call.id
                );
                self.emit_approval_request(ApprovalRequest {
                    id: approval_id.clone(),
                    tool: tool_call.name.clone(),
                    args: tool_call.args.clone(),
                    diff: diff.clone(),
                })
                .await;

                match self.wait_for_approval(&approval_id).await? {
                    ApprovalDecision::Allow => {
                        self.emit_diff(tool_call, diff);
                        Ok(())
                    }
                    ApprovalDecision::AllowAlways => {
                        self.policy
                            .allow_always_call(&tool_call.name, &tool_call.args);
                        self.emit_diff(tool_call, diff);
                        Ok(())
                    }
                    ApprovalDecision::Deny => Err(ReactError::Tool(format!(
                        "permission denied: {}",
                        tool_call.name
                    ))),
                }
            }
        }
    }

    /// Preview the file change of an `edit`, `write` or `delete` call; `None` for other tools.
    async fn preview_diff(&self, tool_call: &ToolCall) -> Option<FileDiff> {
        let tool = self.tools.get(&tool_call.name)?;
        let args = tool_call.args.clone();
        let change = tokio::task::spawn_blocking(move || tool.preview(&args))
            .await
            .ok()??;
        Some(change.to_diff())
    }

    /// Tell renderers what an allowed call is about to change. Ephemeral: broadcast only,
    /// never session-logged (the approval request and tool result are).
    fn emit_diff(&self, tool_call: &ToolCall, diff: Option<FileDiff>) {
        if let Some(diff) = diff {
            let _ = self.event_tx.send(Event::diff(tool_call.id.clone(), diff));
        }
    }

    /// Wait for an `Approval` decision matching `approval_id` on the approval
    /// receiver. Returns `Err` if no receiver is configured or the channel
    /// closes before a matching decision arrives.
    pub(super) async fn wait_for_approval(
        &mut self,
        approval_id: &str,
    ) -> Result<ApprovalDecision, ReactError> {
        let Some(rx) = &mut self.approval_rx else {
            return Err(ReactError::Tool(
                "approval required for tool but no approval receiver configured".to_string(),
            ));
        };

        while let Some(approval) = rx.recv().await {
            if approval.id == approval_id {
                return Ok(approval.decision);
            }
        }

        Err(ReactError::Stopped {
            reason: "approval channel closed before decision".into(),
        })
    }

    /// Emit an approval request event.
    pub(super) async fn emit_approval_request(&mut self, req: ApprovalRequest) {
        self.emit_event(Event::ApprovalRequest(req));
    }
}
