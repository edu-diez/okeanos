use super::*;

impl<M: Model + 'static> ReactLoop<M> {
    /// Check the session cap before executing a tool. Without a cap there is
    /// nothing to enforce, so unknown pricing never blocks a call; with one,
    /// unknown pricing fails closed.
    pub(super) async fn check_cost_budget(
        &mut self,
        tool_call: &ToolCall,
    ) -> Result<(), ReactError> {
        let Some(tracker) = &mut self.cost_tracker else {
            return Ok(()); // Cost tracking not enabled
        };
        if tracker.session_cap_usd().is_none() {
            return Ok(());
        }
        // Estimate input tokens from tool call args
        let input_tokens = crate::context::tokens::TokenCounter.count(&tool_call.args.to_string());
        // Estimate output tokens (rough heuristic: 1000 tokens for tool result)
        let estimated_output_tokens = 1000;

        // Check session cap
        let estimated_cost = tracker
            .estimate_tool_call_cost(input_tokens, estimated_output_tokens)
            .map_err(ReactError::CostBudget)?;

        tracker
            .check_session_cap(estimated_cost.total_cost_usd())
            .map_err(ReactError::CostBudget)?;

        Ok(())
    }

    /// Check if a tool call requires expensive call confirmation.
    ///
    /// If the estimated cost exceeds the configured threshold, emits an ApprovalRequest
    /// and waits for user decision. Returns an error if denied.
    pub(super) async fn check_expensive_call_confirmation(
        &mut self,
        tool_call: &ToolCall,
    ) -> Result<(), ReactError> {
        let Some(tracker) = &self.cost_tracker else {
            return Ok(()); // Cost tracking not enabled
        };

        // Estimate input tokens from tool call args
        let input_tokens = crate::context::tokens::TokenCounter.count(&tool_call.args.to_string());
        // Estimate output tokens (rough heuristic: 1000 tokens for tool result)
        let estimated_output_tokens = 1000;

        // Check if estimated cost exceeds expensive call confirmation threshold
        let estimated_cost =
            match tracker.estimate_tool_call_cost(input_tokens, estimated_output_tokens) {
                Ok(cost) => cost,
                Err(_) => return Ok(()), // Unknown pricing - fail open for confirmation (budget check handles fail-closed)
            };

        if !tracker.requires_expensive_call_confirmation(estimated_cost.total_cost_usd()) {
            return Ok(()); // Below threshold, no confirmation needed
        }

        // Check if tool has session allow-always grant (skip confirmation)
        if self
            .policy
            .has_session_allow_call(&tool_call.name, &tool_call.args)
        {
            return Ok(());
        }

        // Emit approval request and pause the loop until a decision arrives.
        let approval_id = format!(
            "{}approval-expensive-{}",
            self.approval_prefix, self.iteration
        );
        self.emit_approval_request(ApprovalRequest {
            id: approval_id.clone(),
            tool: tool_call.name.clone(),
            args: tool_call.args.clone(),
            diff: None,
        })
        .await;

        let decision = self.wait_for_approval(&approval_id).await?;

        match decision {
            ApprovalDecision::Allow => {}
            ApprovalDecision::AllowAlways => {
                self.policy
                    .allow_always_call(&tool_call.name, &tool_call.args);
            }
            ApprovalDecision::Deny => {
                return Err(ReactError::Tool(format!(
                    "permission denied (expensive call): {}",
                    tool_call.name
                )));
            }
        }

        Ok(())
    }

    /// Record model usage cost from a completion response.
    ///
    /// This is the only source of spend: the provider bills tool args and
    /// results as prompt tokens of the next call, so pricing them again per tool
    /// call would double-count.
    pub(super) async fn record_model_usage(&mut self, usage: &crate::model::Usage) {
        let Some(tracker) = &mut self.cost_tracker else {
            return; // Cost tracking not enabled
        };
        tracker.record_usage(usage);
        let turn_spent = tracker.turn_spent_usd();
        tracker
            .check_per_turn_warning(turn_spent, &self.event_tx)
            .await;
        if let Some(notice) = tracker.take_unknown_pricing_notice() {
            self.emit_log(crate::events::LogLevel::Warn, notice).await;
        }
    }
}
