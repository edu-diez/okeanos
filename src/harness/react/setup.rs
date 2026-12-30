use super::*;

pub struct ProviderModelSettings {
    pub conversation: Conversation,
    pub tools: ToolRegistry,
    pub generation_params: crate::model::GenerationParams,
}

impl<M: Model + 'static> ReactLoop<M> {
    /// Create a new ReAct loop.
    pub fn new(
        model: Arc<M>,
        conversation: Conversation,
        tools: ToolRegistry,
        config: ReactConfig,
        event_tx: EventSender,
    ) -> Self {
        let reasoning_control = ReasoningControl::new(
            model.capabilities(),
            config.generation_params.reasoning.clone(),
        );
        let mut loop_ = Self {
            model,
            reasoning_control,
            summarizer: None,
            conversation,
            tools,
            config,
            event_tx,
            iteration: 0,
            retries: 0,
            start_time: Instant::now(),
            shutdown_rx: None,
            policy: Policy::new(vec![]),
            hooks: Arc::new(crate::harness::hooks::Hooks::default()),
            session_started: false,
            approval_rx: None,
            answer_rx: None,
            steer: None,
            session: None,
            cost_tracker: None,
            snapshot_store: None,
            compaction_manager: None,
            pending_compaction: None,
            tool_cache: None,
            event_index: 0,
            project_root: None,
            workspace_scope: None,
            agent_registry: None,
            mcp_summary: None,
            subagent_handles: Vec::new(),
            spawn_budget: 64,
            delegation_depth: 0,
            approval_prefix: String::new(),
            model_resolver: None,
            agent_slots: Arc::new(tokio::sync::Semaphore::new(MAX_PARALLEL_AGENTS)),
            approval_routes: Arc::default(),
            approval_router_started: false,
            answer_routes: Arc::default(),
            answer_router_started: false,
            context_snapshot: None,
            question_seq: 0,
            clarification_memory: std::collections::HashMap::new(),
            stall: StallDetector::default(),
            verify: None,
            checks: Vec::new(),
            recovery: recovery::Recovery::default(),
            last_truncated: false,
            output_guard: Default::default(),
            tokens_in_total: 0,
            cache_read_tokens_total: 0,
            tokens_out_total: 0,
            meta_emitted: false,
            last_call: None,
            deferred_model_events: None,
            context_warned: None,
        };
        loop_.refresh_tool_overhead();
        loop_
    }

    /// Set the project root for selective context inclusion.
    pub fn with_project_root(mut self, project_root: std::path::PathBuf) -> Self {
        self.project_root = Some(project_root);
        self
    }

    /// Bind session-local file and process execution to one workspace.
    pub fn with_workspace_scope(
        mut self,
        scope: Arc<crate::tool::workspace::WorkspaceScope>,
    ) -> Self {
        self.policy.set_base_dir(scope.base_dir());
        self.workspace_scope = Some(scope);
        self.refresh_tool_overhead();
        self
    }

    pub(crate) fn workspace_scope(&self) -> Option<&Arc<crate::tool::workspace::WorkspaceScope>> {
        self.workspace_scope.as_ref()
    }

    /// Get the event sender for emitting events.
    pub fn event_tx(&self) -> EventSender {
        self.event_tx.clone()
    }

    /// Get the tool registry.
    pub fn tools(&self) -> &ToolRegistry {
        &self.tools
    }

    /// Get the model.
    pub fn model(&self) -> &Arc<M> {
        &self.model
    }

    /// Replace the model between turns for a session-only model switch.
    /// The conversation keeps its history, tier and context cap.
    pub fn set_model(&mut self, model: Arc<M>) -> bool {
        if self.model.model_id() != model.model_id() {
            self.recovery.tier_source = crate::events::ModelTierSource::Session;
        }
        self.recovery.model_id = model.model_id().to_string();
        self.install_model(model, None)
    }

    /// Apply fresh provider setup settings without replacing the running session.
    pub fn reload_provider_model(
        &mut self,
        model: Arc<M>,
        settings: ProviderModelSettings,
        config: &crate::config::Config,
        name: &str,
        tool_names: &mut Vec<String>,
    ) {
        let ProviderModelSettings {
            mut conversation,
            tools,
            generation_params,
        } = settings;
        conversation.replace_messages(self.conversation.messages().to_vec());
        self.conversation = conversation;
        self.tools.replace_eager_group(tool_names, tools);
        self.recovery = recovery::Recovery {
            profile_recorded: self.recovery.profile_recorded && self.recovery.model_id == name,
            ..Default::default()
        };
        self.verify = verify::VerifyConfig::from_section(config.verify.as_ref());
        self.apply_model_overrides(config, name);
        self.compaction_manager = self.compaction_manager.as_ref().map(|_| {
            CompactionManager::new(
                CompactionConfig::from_section(config.compaction.as_ref())
                    .scaled_for_window(self.conversation.cap().max_tokens),
            )
        });
        let reasoning = generation_params
            .reasoning
            .as_ref()
            .map_or("default", |level| level.as_str())
            .to_string();
        self.config.generation_params = generation_params;
        self.install_model(model, Some(&reasoning));
    }

    /// Replace the conversation history with a restored session's messages (`/sessions`).
    ///
    /// The system prompt, tools, model, snapshots and cost total stay; what belonged to the
    /// old conversation (a background compaction, what compactions recorded, answers kept for
    /// clarification) is dropped. Call between turns. Returns how many messages did not fit
    /// under the context cap and were left out. Emits a `status` event.
    pub fn restore_history(&mut self, messages: Vec<crate::events::Message>) -> usize {
        self.pending_compaction = None;
        if let Some(manager) = &mut self.compaction_manager {
            manager.forget_history();
        }
        self.clarification_memory.clear();
        self.last_truncated = false;
        let left_out = self.conversation.restore_history(messages);
        self.sync_compaction_state();
        self.refresh_context_snapshot();
        let status = self.status_snapshot();
        self.emit_event(crate::events::Event::Status(status));
        left_out
    }

    fn install_model(&mut self, model: Arc<M>, configured_reasoning: Option<&str>) -> bool {
        if let Some(tracker) = &mut self.cost_tracker {
            tracker.set_model(model.model_id().to_string(), model.capabilities().clone());
        }
        let (reasoning_reset, _) = self
            .reasoning_control
            .set_model_capabilities(model.capabilities());
        if let Some(level) = configured_reasoning {
            let _ = self.reasoning_control.set(level);
        }
        self.model = model;
        self.output_guard.reset_model();
        self.refresh_tool_overhead();
        self.refresh_context_snapshot();
        let status = self.status_snapshot();
        self.emit_event(crate::events::Event::Status(status));
        reasoning_reset
    }

    /// Shared control surface for runtime reasoning changes from RPC.
    pub fn reasoning_control(&self) -> ReasoningControl {
        self.reasoning_control.clone()
    }

    /// Change the session reasoning level after validating it against this model.
    pub async fn set_reasoning(&mut self, level: &str) -> Result<(), String> {
        let status = self.reasoning_control.set(level)?;
        if let Some(status) = status {
            self.emit_event(crate::events::Event::Status(status));
        } else {
            self.emit_status().await;
        }
        Ok(())
    }

    pub fn reasoning_level(&self) -> Option<crate::model::ReasoningLevel> {
        self.reasoning_control.current()
    }

    pub fn reasoning_levels(&self) -> Vec<String> {
        self.reasoning_control.levels()
    }

    /// Get the model capabilities.
    pub fn model_capabilities(&self) -> &ModelCapabilities {
        self.model.capabilities()
    }

    /// Get the ReactConfig.
    pub fn config(&self) -> &ReactConfig {
        &self.config
    }

    /// Get the cost tracker.
    pub fn cost_tracker(&self) -> Option<&CostTracker> {
        self.cost_tracker.as_ref()
    }

    /// Get the project root.
    pub fn project_root(&self) -> Option<&std::path::PathBuf> {
        self.project_root.as_ref()
    }

    /// Get the permission policy.
    pub fn policy(&self) -> &Policy {
        &self.policy
    }

    /// Get the lifecycle hooks.
    pub fn hooks(&self) -> Arc<crate::harness::hooks::Hooks> {
        self.hooks.clone()
    }

    /// Get the session manager.
    pub fn session(&self) -> Option<Arc<Mutex<SessionManager>>> {
        self.session.clone()
    }

    /// Get the snapshot store.
    pub fn snapshot_store(&self) -> Option<Arc<Mutex<SnapshotStore>>> {
        self.snapshot_store.clone()
    }

    /// Get the conversation.
    pub fn conversation(&self) -> &Conversation {
        &self.conversation
    }

    /// Get the current iteration count.
    pub fn iteration(&self) -> usize {
        self.iteration
    }

    /// Set the session manager for logging events to a session log.
    pub fn with_session(mut self, session: SessionManager) -> Self {
        self.session = Some(Arc::new(Mutex::new(session)));
        self
    }

    /// Set the session manager from an Arc (for sharing).
    pub fn with_session_arc(mut self, session: Arc<Mutex<SessionManager>>) -> Self {
        self.session = Some(session);
        self
    }

    /// Set the shutdown signal receiver.
    pub fn with_shutdown(mut self, rx: mpsc::Receiver<()>) -> Self {
        self.shutdown_rx = Some(rx);
        self
    }

    /// Set the permission policy used to gate tool execution.
    pub fn with_policy(mut self, policy: Policy) -> Self {
        self.policy = policy;
        if let Some(scope) = &self.workspace_scope {
            self.policy.set_base_dir(scope.base_dir());
        }
        self
    }

    /// Set the lifecycle hooks run around tool calls.
    pub fn with_hooks(mut self, hooks: Arc<crate::harness::hooks::Hooks>) -> Self {
        self.hooks = hooks;
        self
    }

    /// Set the approval decision receiver.
    ///
    /// When a tool requires approval, the loop emits an `ApprovalRequest`
    /// event and waits on this channel for a matching `Approval` decision
    /// before resuming.
    pub fn with_approval_receiver(mut self, rx: mpsc::Receiver<Approval>) -> Self {
        self.approval_rx = Some(rx);
        self
    }

    /// Set the answer receiver.
    ///
    /// When the model calls `ask`, the loop emits a `Question` event and waits on this
    /// channel for the matching `Answer`. Without a receiver nobody can answer, so every
    /// question resolves as `unavailable` and the model proceeds on its best assumption.
    pub fn with_answer_receiver(mut self, rx: mpsc::Receiver<Answer>) -> Self {
        self.answer_rx = Some(rx);
        self
    }

    /// Let the user steer a running turn (M45).
    ///
    /// Messages sent through the inbox while a turn runs are appended to the conversation
    /// as user messages at the next iteration boundary (never between a tool call and its
    /// result) and announced as `message` events with `extras.steered`. Only the top-level
    /// loop is steerable; sub-agents never get an inbox.
    pub fn with_steering(mut self, inbox: crate::harness::steering::SteerInbox) -> Self {
        self.steer = Some(inbox);
        self
    }

    /// Set the retry policy for provider errors.
    pub fn with_retry_policy(mut self, policy: RetryPolicy) -> Self {
        self.config.retry_policy = policy;
        self
    }

    /// Set the fallback strategy configuration.
    pub fn with_fallback(mut self, config: FallbackConfig) -> Self {
        self.config.fallback = config;
        self
    }

    /// Set the cost tracker for budget enforcement.
    pub fn with_cost_tracker(mut self, tracker: CostTracker) -> Self {
        self.cost_tracker = Some(tracker);
        self
    }

    /// Set the snapshot store for git snapshots before destructive actions.
    pub fn with_snapshot_store(mut self, store: SnapshotStore) -> Self {
        self.snapshot_store = Some(Arc::new(Mutex::new(store)));
        self
    }

    /// Set the snapshot store from an Arc (for sharing).
    pub fn with_snapshot_store_arc(mut self, store: Arc<Mutex<SnapshotStore>>) -> Self {
        self.snapshot_store = Some(store);
        self
    }

    /// Set the compaction manager for context compaction.
    pub fn with_compaction(mut self, config: CompactionConfig) -> Self {
        let config = config.scaled_for_window(self.conversation.cap().max_tokens);
        self.compaction_manager = Some(CompactionManager::new(config));
        self
    }

    /// Run the `[verify]` command after successful edits/writes.
    pub fn with_verify(mut self, section: Option<&crate::config::VerifySection>) -> Self {
        self.verify = verify::VerifyConfig::from_section(section);
        self
    }

    /// Configure checks that run when a turn stops after successful file changes.
    pub fn with_checks(mut self, checks: &[crate::config::CheckSection]) -> Self {
        self.checks = checks.to_vec();
        self
    }

    /// Use a different (typically cheaper) model to write compaction summaries.
    pub fn with_summarizer_model(mut self, model: Arc<dyn Model>) -> Self {
        self.summarizer = Some(model);
        self
    }

    /// Set the tool result cache for idempotent tool calls (read, grep).
    pub fn with_tool_cache(mut self, config: CacheConfig) -> Self {
        self.tool_cache = Some(ToolResultCache::new(config));
        self
    }

    /// Report MCP availability in status events.
    pub fn with_mcp_summary(mut self, summary: Option<crate::events::McpSummary>) -> Self {
        self.mcp_summary = summary;
        self
    }

    /// Set the agent registry for sub-agent delegation. Also registers the
    /// `agent`, `wait_agent` and `exit_plan` tools (the loop handles them).
    pub fn with_agent_registry(mut self, registry: Arc<crate::config::AgentRegistry>) -> Self {
        use crate::tool::agent::{AgentTool, ExitPlanTool, WaitAgentTool};
        let mut names = registry.names();
        names.sort();
        self.tools
            .register(AgentTool::new(registry.describe(), names));
        self.tools.register(WaitAgentTool);
        self.tools.register(ExitPlanTool);
        self.refresh_tool_overhead();
        self.agent_registry = Some(registry);
        self
    }

    pub(super) fn refresh_tool_overhead(&mut self) {
        let specs = self.tools.specs();
        let overhead = tool_overhead_tokens(&specs, self.model.capabilities().tool_calling);
        let mut environment = String::new();
        self.append_execution_context(&mut environment);
        self.conversation
            .set_tool_overhead(overhead + crate::context::TokenCounter.count(&environment));
    }

    /// Set how to build models for profiles that name one explicitly.
    pub fn with_model_resolver(
        mut self,
        resolver: crate::harness::subagent::ModelResolver,
    ) -> Self {
        self.model_resolver = Some(resolver);
        self
    }

    /// Model resolver for sub-agent profiles.
    pub fn model_resolver(&self) -> Option<crate::harness::subagent::ModelResolver> {
        self.model_resolver
            .clone()
            .or_else(crate::harness::subagent::global_model_resolver)
    }

    /// Concurrency limiter shared by all sub-agents of this loop.
    pub fn agent_slots(&self) -> Arc<tokio::sync::Semaphore> {
        self.agent_slots.clone()
    }

    /// Set the delegation depth of this loop (children run at parent + 1).
    pub fn with_delegation_depth(mut self, depth: u32) -> Self {
        self.delegation_depth = depth;
        self
    }

    /// Prefix for this loop's approval ids so decisions can be routed back.
    pub fn with_approval_prefix(mut self, prefix: String) -> Self {
        self.approval_prefix = prefix;
        self
    }

    /// Get the compaction manager config.
    pub fn compaction_config(&self) -> Option<CompactionConfig> {
        self.compaction_manager
            .as_ref()
            .map(|cm| cm.config().clone())
    }

    /// Get the tool cache config.
    pub fn tool_cache_config(&self) -> Option<CacheConfig> {
        self.tool_cache.as_ref().map(|tc| tc.config().clone())
    }

    /// Get the agent registry.
    pub fn agent_registry(&self) -> Option<Arc<crate::config::AgentRegistry>> {
        self.agent_registry.clone()
    }

    /// Get the current delegation depth.
    pub fn delegation_depth(&self) -> u32 {
        self.delegation_depth
    }

    /// Get the remaining spawn budget.
    pub fn spawn_budget(&self) -> u32 {
        self.spawn_budget
    }
}
