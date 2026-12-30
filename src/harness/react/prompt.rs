use super::*;

pub(super) fn tool_overhead_tokens(specs: &[crate::tool::ToolSpec], native_tools: bool) -> usize {
    let counter = crate::context::TokenCounter;
    if native_tools {
        crate::context::report::tool_schema_tokens(specs)
    } else if specs.is_empty() {
        0
    } else {
        counter.count(&TextToolParser::generate_system_prompt_snippet(specs))
    }
}

/// Transient task reminder for small models: the latest user request, restated
/// when it is `GOAL_REMINDER_GAP`+ messages behind and the last message is a tool result.
pub(super) fn goal_reminder(messages: &[ModelMessage]) -> Option<String> {
    let last_user = messages.iter().rposition(|m| m.role == ModelRole::User)?;
    if messages.last()?.role != ModelRole::Tool || messages.len() - last_user <= GOAL_REMINDER_GAP {
        return None;
    }
    // Steering messages refine the request they follow, so the reminder carries both.
    let request = messages[..=last_user]
        .iter()
        .rposition(|m| m.role == ModelRole::User && !m.extras.steered)
        .unwrap_or(last_user);
    let task: String = messages[request..=last_user]
        .iter()
        .filter(|m| m.role == ModelRole::User)
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n")
        .chars()
        .take(600)
        .collect();
    Some(format!(
        "[Reminder] The task you are working on: {task}\n\
         Keep going until it is done, then reply with a short summary. Do not repeat steps you already finished."
    ))
}

/// Messages after the last user message before the task is restated.
const GOAL_REMINDER_GAP: usize = 8;

/// Appended to the system prompt while the permission mode is plan.
const PLAN_MODE_NOTE: &str = "\n\nPLAN MODE ACTIVE: you cannot modify files. Investigate with \
read-only tools (delegate broad searches to the `explore` agent), clarify any ambiguous \
requirements with `ask` (prefer `ask` over listing options in prose), then call `exit_plan` with \
a concrete step-by-step plan. Do not start implementing until it is approved.";

impl<M: Model + 'static> ReactLoop<M> {
    pub(super) fn append_execution_context(&self, prompt: &mut String) {
        let cwd = self
            .tools
            .get("run")
            .and_then(|tool| {
                tool.as_any()
                    .downcast_ref::<crate::tool::RunTool>()
                    .and_then(|tool| tool.working_dir())
                    .map(std::path::Path::to_path_buf)
            })
            .or_else(|| {
                self.workspace_scope
                    .as_ref()
                    .map(|scope| scope.base_dir().to_path_buf())
            })
            .or_else(|| std::env::current_dir().ok());
        prompt.push_str(&format!(
            "\n\n## Execution environment\nHost OS: {}. Commands must match this OS; \
             no shell or aliases are implicit.",
            std::env::consts::OS,
        ));
        if let Some(cwd) = cwd {
            prompt.push_str(&format!(
                "\nWorking directory (JSON string): {}",
                serde_json::json!(cwd),
            ));
        }
    }

    /// Describe the context assembled for the next model request.
    pub fn context_breakdown(&self) -> crate::context::ContextBreakdown {
        let request = self.build_model_messages();
        self.context_breakdown_for(&request)
    }

    pub(super) fn context_breakdown_for(
        &self,
        request: &[ModelMessage],
    ) -> crate::context::ContextBreakdown {
        let specs = if self.native_call_fallback() {
            self.tools
                .filtered_specs(&self.config.fallback.reduced_tool_set)
        } else {
            self.tools.specs()
        };
        self.conversation
            .estimate_request(&specs, request, self.model.capabilities().tool_calling)
    }

    /// Share a live context estimate with the UI or RPC transport.
    pub fn with_context_snapshot(
        mut self,
        snapshot: Arc<RwLock<crate::context::ContextBreakdown>>,
    ) -> Self {
        let report = self.context_breakdown();
        *snapshot.write().unwrap_or_else(|e| e.into_inner()) = report;
        self.context_snapshot = Some(snapshot);
        self
    }

    pub(super) fn refresh_context_snapshot(&self) {
        let request = self.build_model_messages();
        self.refresh_context_snapshot_for(&request);
    }

    pub(super) fn refresh_context_snapshot_for(&self, request: &[ModelMessage]) {
        if let Some(snapshot) = &self.context_snapshot {
            let report = self.context_breakdown_for(request);
            *snapshot.write().unwrap_or_else(|e| e.into_inner()) = report;
        }
    }

    /// Run selective context inclusion to find relevant files for the current task.
    ///
    /// This uses the conversation's selective context configuration (based on model tier)
    /// to scan the project for files matching symbols/terms from the user prompt and
    /// recent conversation history. The included files are added to the conversation context.
    /// Expand the prompt with file context.
    ///
    /// Files mentioned as `@path` are always appended to the user message;
    /// keyword scanning of the project only runs when `auto_scan` is enabled.
    /// Context goes into the user message (not the system prompt) so the
    /// cached prefix stays stable.
    pub(super) async fn expand_prompt(&mut self, prompt: &str) -> String {
        let Some(project_root) = self.project_root.clone() else {
            return prompt.to_string();
        };
        let config = self.conversation.selective_config().clone();
        let counter = crate::context::tokens::TokenCounter;

        let mut files = crate::context::selective::expand_mentions(
            &project_root,
            prompt,
            &config,
            &counter,
            &|path| match &self.workspace_scope {
                Some(scope) => scope.guard_read(path).is_ok(),
                None => crate::tool::workspace::guard_read(path).is_ok(),
            },
        );

        if config.auto_scan {
            let terms = self.build_search_terms(prompt);
            if !terms.is_empty() {
                let cfg = config.clone();
                let root = project_root.clone();
                let scanned = tokio::task::spawn_blocking(move || {
                    crate::context::selective::find_relevant_files(
                        &root,
                        &terms,
                        &cfg,
                        &crate::context::tokens::TokenCounter,
                    )
                })
                .await;
                match scanned {
                    Ok(Ok(found)) => {
                        for f in found {
                            if files.len() < config.max_files
                                && !files.iter().any(|x| x.path == f.path)
                            {
                                files.push(f);
                            }
                        }
                    }
                    Ok(Err(e)) => {
                        self.emit_log(
                            LogLevel::Debug,
                            format!("Selective context scan failed: {e}"),
                        )
                        .await;
                    }
                    Err(_) => {}
                }
            }
        }

        if files.is_empty() {
            return prompt.to_string();
        }
        let total_tokens: usize = files.iter().map(|f| f.tokens).sum();
        self.emit_log(
            LogLevel::Debug,
            format!(
                "Selective context: included {} files ({} tokens)",
                files.len(),
                total_tokens
            ),
        )
        .await;
        format!(
            "{prompt}{}",
            crate::context::selective::build_file_context(&files)
        )
    }

    /// Build search terms from the current prompt and recent conversation history.
    pub(super) fn build_search_terms(&self, prompt: &str) -> String {
        // Start with terms from the current prompt
        let mut terms = crate::context::selective::extract_search_terms(prompt);

        // Add terms from recent user messages (last 3)
        let recent_user_messages: Vec<_> = self
            .conversation
            .messages()
            .iter()
            .rev()
            .filter(|m| m.role == crate::events::MessageRole::User)
            .take(3)
            .collect();

        for msg in recent_user_messages {
            let msg_terms = crate::context::selective::extract_search_terms(&msg.content);
            terms.extend(msg_terms);
        }

        // Deduplicate
        terms.sort();
        terms.dedup();
        terms.join("|")
    }

    /// Build model messages using a shorter system prompt (Small tier
    /// template) and recent history, for use in fallback attempts.
    pub(super) fn build_simpler_model_messages(&self) -> Vec<ModelMessage> {
        use crate::model::model_trait::system_prompt_template;

        let mut simpler_prompt = system_prompt_template(ModelTier::Small).to_string();
        self.append_execution_context(&mut simpler_prompt);
        if self.policy.mode() == crate::harness::policy::PermissionMode::Plan {
            simpler_prompt.push_str(PLAN_MODE_NOTE);
        }
        let specs = self
            .tools
            .filtered_specs(&self.config.fallback.reduced_tool_set);
        if !self.model.capabilities().tool_calling {
            simpler_prompt.push_str(&TextToolParser::generate_system_prompt_snippet(&specs));
        }
        append_fallback_project_context(&mut simpler_prompt, self.conversation.prompt_components());
        let mut messages = Vec::with_capacity(self.conversation.message_count() + 1);

        messages.push(ModelMessage {
            role: ModelRole::System,
            content: simpler_prompt,
            ..Default::default()
        });

        // Include recent history only (fewer turns for simpler prompt).
        let max_turns = 3;
        let history = self.conversation.messages();
        let mut start = history.len().saturating_sub(max_turns * 2);
        // Keep the entire native exchange when the history window cuts into tool results.
        if self.model.capabilities().tool_calling {
            while start > 0 && history[start].role == crate::events::MessageRole::Tool {
                start -= 1;
            }
        }
        let task_index = history
            .iter()
            .rposition(|msg| msg.role == crate::events::MessageRole::User && !msg.extras.steered);
        let mut selected: Vec<usize> = (start..history.len()).collect();
        if let Some(task_index) = task_index
            && !selected.contains(&task_index)
        {
            selected.push(task_index);
            selected.sort_unstable();
        }
        let native_history = self
            .model
            .capabilities()
            .tool_calling
            .then(|| self.conversation.to_model_messages());
        for index in selected {
            if let Some(history) = &native_history {
                messages.push(history[index + 1].clone());
                continue;
            }
            let msg = &history[index];
            messages.push(ModelMessage {
                role: match msg.role {
                    crate::events::MessageRole::User => ModelRole::User,
                    crate::events::MessageRole::Assistant => ModelRole::Assistant,
                    crate::events::MessageRole::Tool => ModelRole::Tool,
                    crate::events::MessageRole::System => ModelRole::System,
                },
                content: msg.content.clone(),
                tool_calls: msg.tool_calls.clone(),
                tool_call_id: msg.tool_call_id.clone(),
                // For simpler prompt (Small tier), don't include thinking
                thinking: None,
                extras: crate::model::MessageExtras {
                    images: msg.extras.images.clone(),
                    is_error: msg.extras.is_error,
                    ..Default::default()
                },
            });
        }

        if !self.model.capabilities().tool_calling {
            serialize_text_tool_exchange(&mut messages);
        }
        messages
    }

    /// Build the model messages, injecting a text-based tool schema into the
    /// system prompt when the model does not support native function calling.
    pub(super) fn build_model_messages(&self) -> Vec<ModelMessage> {
        if self.native_call_fallback() {
            return self.build_simpler_model_messages();
        }
        let mut messages = self.conversation.to_model_messages();

        if let Some(system_msg) = messages.first_mut() {
            self.append_execution_context(&mut system_msg.content);
        }

        if self.policy.mode() == crate::harness::policy::PermissionMode::Plan
            && let Some(system_msg) = messages.first_mut()
        {
            system_msg.content.push_str(PLAN_MODE_NOTE);
        }

        // For models without native tool calling, inject a text-based schema
        // description into the system prompt so the model knows how to invoke
        // tools via text.
        if !self.model.capabilities().tool_calling {
            let specs = self.tools.specs();
            if !specs.is_empty() {
                let snippet = TextToolParser::generate_system_prompt_snippet(&specs);
                if let Some(system_msg) = messages.first_mut() {
                    system_msg.content.push_str(&snippet);
                }
            }
        }

        // Small models drift on long tool chains: restate the task transiently
        // (never persisted) once it has scrolled far behind the latest results.
        if self.conversation.tier() == crate::model::ModelTier::Small
            && let Some(reminder) = goal_reminder(&messages)
        {
            messages.push(ModelMessage {
                role: crate::model::ModelRole::User,
                content: reminder,
                ..Default::default()
            });
        }

        if !self.model.capabilities().tool_calling {
            serialize_text_tool_exchange(&mut messages);
        }
        messages
    }
}

fn append_fallback_project_context(
    prompt: &mut String,
    components: &crate::context::conversation::PromptComponents,
) {
    const MAX_CONTEXT_BYTES: usize = 4_000;
    let mut remaining = MAX_CONTEXT_BYTES;
    for instruction in &components.instructions {
        if remaining == 0 {
            break;
        }
        let content = truncate_at_char_boundary(&instruction.content, remaining);
        prompt.push_str(&format!(
            "\n\n## Project instructions: {}\n{}",
            instruction.path.display(),
            content
        ));
        remaining = remaining.saturating_sub(content.len());
    }
    for (heading, text) in [
        ("Memory index", &components.memory_index),
        ("Skills index", &components.skills_index),
    ] {
        if remaining == 0 || text.is_empty() {
            continue;
        }
        let content = truncate_at_char_boundary(text, remaining);
        prompt.push_str(&format!("\n\n## {heading}\n{content}"));
        remaining = remaining.saturating_sub(content.len());
    }
}

fn truncate_at_char_boundary(text: &str, max_bytes: usize) -> &str {
    let mut end = text.len().min(max_bytes);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn serialize_text_tool_exchange(messages: &mut [ModelMessage]) {
    for message in messages {
        match message.role {
            ModelRole::Assistant => {
                if let Some(calls) = message.tool_calls.take() {
                    for call in calls {
                        message.content.push_str(&format!(
                            "\n<tool_call name=\"{}\">{}</tool_call>",
                            call.name, call.args
                        ));
                    }
                }
            }
            ModelRole::Tool => {
                message.role = ModelRole::User;
                message.content = format!("Tool result:\n{}", message.content);
                message.tool_call_id = None;
            }
            _ => {}
        }
    }
}
