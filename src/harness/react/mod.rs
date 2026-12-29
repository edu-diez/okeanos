//! ReAct loop — core control flow: think → tool → observe → repeat.
//!
//! Concern map: setup/configuration in `setup`; request construction in `prompt`;
//! provider streaming/retries in `model_call`; text-tool adaptation in `text_tools`;
//! events and persistence in `recording`. Turn orchestration stays here.

use crate::context::compaction::{CompactionConfig, CompactionManager};
use crate::context::{Conversation, ConversationError};
use crate::cost::{CostBudgetError, CostTracker};
use crate::events::{
    Answer, Approval, ApprovalDecision, ApprovalRequest, CompactionEvent, CompactionTrigger,
    ContextWarning, ContextWarningLevel, Event, EventSender, FileDiff, LogLevel, Message,
    MessageRole, SubAgentComplete, SubAgentError, ToolCall, ToolCallStatus, ToolResult,
};
use crate::harness::retry::{RetryDecision, RetryPolicy};
use crate::model::text_tool::{TextToolError, TextToolParser};
use crate::model::{
    GenerationParams, Model, ModelCapabilities, ModelError, ModelMessage, ModelResponse, ModelRole,
    ModelTier,
};
use crate::session::SessionManager;
use crate::snapshot::store::{SnapshotEntry, SnapshotError, SnapshotStore};
use crate::tool::tool_trait::ToolCategory;
use crate::tool::{CacheConfig, ToolRegistry, ToolResultCache};
use anyhow::Context as _;
use futures::StreamExt;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::Instrument as _;

use super::gate::GateVerdict;
use super::policy::{Policy, PolicyDecision};

mod ask;
mod authorize;
mod budget;
mod checks;
mod compaction_glue;
mod config;
mod dispatch;
mod error;
mod model_call;
mod output_limit;
mod parallel;
mod prompt;
mod reasoning;
mod recording;
mod recovery;
mod setup;
mod stall;
mod steer;
mod text_tools;
mod verify;
pub use config::{FallbackConfig, ReactConfig};
pub use error::ReactError;
use model_call::CallTiming;
use prompt::tool_overhead_tokens;
pub use reasoning::ReasoningControl;
use recording::{current_timestamp, tool_result_from_exec};
pub use setup::ProviderModelSettings;
use stall::{REFUSAL_STOP, StallDetector, Verdict, call_signature};

/// Result of a single ReAct iteration.
#[derive(Debug, Clone, PartialEq)]
pub enum LoopDecision {
    /// Continue to next iteration.
    Continue,
    /// Task completed successfully.
    Complete(String),
    /// Loop stopped due to error or limit.
    Stop(String),
}

/// The ReAct loop harness.
pub struct ReactLoop<M: Model> {
    model: Arc<M>,
    reasoning_control: ReasoningControl,
    /// Optional cheaper model used to write compaction summaries.
    summarizer: Option<Arc<dyn Model>>,
    conversation: Conversation,
    tools: ToolRegistry,
    config: ReactConfig,
    event_tx: EventSender,
    iteration: usize,
    retries: u32,
    start_time: Instant,
    shutdown_rx: Option<mpsc::Receiver<()>>,
    policy: Policy,
    hooks: Arc<crate::harness::hooks::Hooks>,
    /// Whether `SessionStart` hooks already ran.
    session_started: bool,
    approval_rx: Option<mpsc::Receiver<Approval>>,
    /// Answers to `ask` questions; without it a question resolves as `unavailable`.
    answer_rx: Option<mpsc::Receiver<Answer>>,
    /// Messages the user sends to the running turn; without it the turn cannot be steered.
    steer: Option<crate::harness::steering::SteerInbox>,
    /// Optional session manager for logging events to session log.
    session: Option<Arc<Mutex<SessionManager>>>,
    /// Optional cost tracker for budget enforcement.
    cost_tracker: Option<CostTracker>,
    /// Optional snapshot store for git snapshots before destructive actions.
    snapshot_store: Option<Arc<Mutex<SnapshotStore>>>,
    /// Optional compaction manager for context compaction.
    compaction_manager: Option<CompactionManager>,
    /// Summary being computed in the background, if any.
    pending_compaction: Option<PendingCompaction>,
    /// Optional tool result cache for idempotent tools (read, grep).
    tool_cache: Option<ToolResultCache>,
    /// Event index counter for snapshot metadata.
    event_index: usize,
    /// Project root for selective context inclusion.
    project_root: Option<std::path::PathBuf>,
    /// Session-owned tool execution scope, when one is explicitly installed.
    workspace_scope: Option<Arc<crate::tool::workspace::WorkspaceScope>>,
    /// Agent registry for sub-agent delegation.
    agent_registry: Option<Arc<crate::config::AgentRegistry>>,
    /// MCP availability reported in status events.
    mcp_summary: Option<crate::events::McpSummary>,
    /// Active sub-agent handles for monitoring and cleanup.
    subagent_handles: Vec<crate::harness::SubAgentHandle>,
    /// Remaining spawn budget for sub-agent delegation (default 64).
    spawn_budget: u32,
    /// Current delegation depth.
    delegation_depth: u32,
    /// Prefix of this loop's approval ids (`"<subagent_id>/"` for sub-agents).
    approval_prefix: String,
    /// Builds models for agent profiles that name one explicitly.
    model_resolver: Option<crate::harness::subagent::ModelResolver>,
    /// Caps concurrently running sub-agents.
    agent_slots: Arc<tokio::sync::Semaphore>,
    /// Where approval decisions for sub-agent requests are delivered.
    approval_routes: crate::harness::subagent::ApprovalRoutes,
    /// Whether the approval router task has been installed.
    approval_router_started: bool,
    /// Where answers to sub-agent questions are delivered.
    answer_routes: crate::harness::subagent::AnswerRoutes,
    /// Whether the answer router task has been installed.
    answer_router_started: bool,
    /// Latest estimate shared with `/context` and RPC clients.
    context_snapshot: Option<Arc<RwLock<crate::context::ContextBreakdown>>>,
    /// Questions asked so far; makes question ids unique within the loop.
    question_seq: u64,
    /// Session memory for proactive clarification: tracks normalized question patterns to
    /// avoid re-asking identical non-generic questions within a session.
    clarification_memory: std::collections::HashMap<ask::ClarificationKey, String>,
    /// Signature of the previous tool call and its consecutive repeat count.
    stall: StallDetector,
    verify: Option<verify::VerifyConfig>,
    checks: Vec<crate::config::CheckSection>,
    recovery: recovery::Recovery,
    /// Whether the last model response was cut off by the output token limit.
    last_truncated: bool,
    /// Recovery state for cut-off and empty replies.
    output_guard: output_limit::OutputGuard,
    /// Provider-reported prompt/completion tokens summed over the loop's calls.
    tokens_in_total: u64,
    /// Prompt tokens served from the provider cache over the loop's calls.
    cache_read_tokens_total: u64,
    tokens_out_total: u64,
    /// Whether `RunMeta` was logged.
    meta_emitted: bool,
    /// Timing of the last successful model call, consumed by `iterate`.
    last_call: Option<CallTiming>,
    /// Hold parent deltas until a reply can be classified while children are outstanding.
    deferred_model_events: Option<Vec<Event>>,
    /// Highest context warning already announced; reset once usage drops (e.g. compaction).
    context_warned: Option<ContextWarningLevel>,
}

/// Sub-agents allowed to run at the same time.
const MAX_PARALLEL_AGENTS: usize = 4;

/// Aborts the wrapped task when dropped so a finished `run()` doesn't leak
/// its signal handler.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A summary being computed off the main loop, with the plan it was made for.
struct PendingCompaction {
    plan: crate::context::CompactionPlan,
    handle: tokio::task::JoinHandle<Result<String, crate::context::CompactionError>>,
}

impl<M: Model + 'static> ReactLoop<M> {
    /// Run `SessionStart` (once) and `UserPromptSubmit` hooks for a new user
    /// prompt. Returns the prompt with any hook context appended, or the
    /// reason a hook rejected it.
    async fn begin_prompt(&mut self, prompt: String) -> Result<String, String> {
        if self.hooks.is_empty() {
            return Ok(prompt);
        }
        let mut extra = Vec::new();
        if !self.session_started {
            self.session_started = true;
            extra.extend(self.hooks.session_start().await);
        }
        let outcome = self.hooks.user_prompt_submit(&prompt).await;
        if let Some(reason) = outcome.blocked {
            return Err(reason);
        }
        extra.extend(outcome.context);
        if extra.is_empty() {
            Ok(prompt)
        } else {
            Ok(format!("{prompt}\n\n[hook context]\n{}", extra.join("\n")))
        }
    }

    /// Run stop-time checks and `Stop` hooks when the model finishes; bounded
    /// feedback prevents either mechanism from looping the agent forever.
    async fn stop_hook_feedback(
        &mut self,
        last_message: &str,
        rounds: &mut u32,
        shutdown_rx: &mut mpsc::Receiver<()>,
    ) -> Result<Option<String>, ReactError> {
        const MAX_STOP_ROUNDS: u32 = 3;
        if *rounds >= MAX_STOP_ROUNDS {
            return Ok(None);
        }
        let mut reasons = self.check_stop_feedback(shutdown_rx).await?;
        if !self.hooks.is_empty()
            && let Some(reason) = self.hooks.stop(last_message).await
        {
            reasons.push(reason);
        }
        if reasons.is_empty() {
            return Ok(None);
        }
        *rounds += 1;
        Ok(Some(format!("[Stop checks/hooks]\n{}", reasons.join("\n"))))
    }

    /// Undo to the previous snapshot.
    pub fn undo(&mut self) -> Result<SnapshotEntry, SnapshotError> {
        let Some(store) = &self.snapshot_store else {
            return Err(SnapshotError::NoSnapshots);
        };
        store.lock().unwrap().undo()
    }

    /// Redo to the next snapshot.
    pub fn redo(&mut self) -> Result<SnapshotEntry, SnapshotError> {
        let Some(store) = &self.snapshot_store else {
            return Err(SnapshotError::NoSnapshots);
        };
        store.lock().unwrap().redo()
    }

    /// Check if undo is available.
    pub fn can_undo(&self) -> bool {
        self.snapshot_store
            .as_ref()
            .map(|s| s.lock().unwrap().can_undo())
            .unwrap_or(false)
    }

    /// Check if redo is available.
    pub fn can_redo(&self) -> bool {
        self.snapshot_store
            .as_ref()
            .map(|s| s.lock().unwrap().can_redo())
            .unwrap_or(false)
    }

    /// Run the ReAct loop until completion or termination.
    pub async fn run(&mut self, initial_prompt: String) -> Result<String, ReactError> {
        let span = tracing::info_span!("run", model = %self.model.model_id());
        self.open_steering();
        let result = self.run_inner(initial_prompt).instrument(span).await;
        self.close_steering();
        self.drop_unsent_steering().await;
        if let Err(e) = &result {
            self.report_failure(e);
            // Dropping the handles aborts any sub-agent still running.
            self.subagent_handles.clear();
        }
        result
    }

    async fn run_inner(&mut self, initial_prompt: String) -> Result<String, ReactError> {
        if let Some(tracker) = &mut self.cost_tracker {
            tracker.start_turn();
        }
        let initial_prompt = match self.begin_prompt(initial_prompt).await {
            Ok(prompt) => prompt,
            Err(reason) => {
                return Err(ReactError::Stopped {
                    reason: format!("prompt blocked by hook: {reason}"),
                });
            }
        };
        // Expand @file mentions (and optional scan) into the user message
        let initial_prompt = self.expand_prompt(&initial_prompt).await;
        self.conversation
            .add_user_message(initial_prompt)
            .context("failed to add initial prompt")?;

        // Emit initial status
        self.emit_status().await;

        // Take initial snapshot
        self.take_snapshot("Session start").await?;
        self.output_guard.reset_turn();
        self.begin_recovery_turn().await;

        // Set up cross-platform signal handling for Ctrl-C / SIGINT
        let (shutdown_tx, mut shutdown_rx) = self
            .shutdown_rx
            .take()
            .map(|rx| (None, rx))
            .unwrap_or_else(|| {
                let (tx, rx) = mpsc::channel(1);
                (Some(tx), rx)
            });

        // Spawn signal handler
        let shutdown_tx_clone = shutdown_tx.clone();
        let _signal_guard = AbortOnDrop(tokio::spawn(async move {
            #[cfg(unix)]
            {
                let mut sigint =
                    tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
                        .expect("failed to install SIGINT handler");
                sigint.recv().await;
            }
            #[cfg(windows)]
            {
                let mut ctrl_c =
                    tokio::signal::windows::ctrl_c().expect("failed to install Ctrl-C handler");
                ctrl_c.recv().await;
            }
            if let Some(tx) = shutdown_tx_clone {
                let _ = tx.send(()).await;
            }
        }));

        let mut stop_rounds = 0u32;
        loop {
            // Deliver reports of finished background sub-agents
            self.drain_subagents().await?;

            // Check shutdown signal
            if shutdown_rx.try_recv().is_ok() {
                self.emit_interrupted(false).await; // Signal-based (SIGINT)
                return Err(ReactError::Interrupted);
            }

            // Check iteration/time limits, warn on context, compact if needed
            self.prepare_iteration().await?;

            // Run one iteration
            let iter_span = tracing::info_span!("iteration", n = self.iteration);
            match self.iterate(&mut shutdown_rx).instrument(iter_span).await? {
                LoopDecision::Continue => {
                    self.iteration += 1;
                    self.after_iteration(&mut shutdown_rx).await?;
                    // Take snapshot at loop boundary
                    self.take_boundary_snapshot().await?;
                    self.maybe_start_background_compaction();
                    continue;
                }
                LoopDecision::Complete(result) => {
                    if self.settle_subagents(&mut shutdown_rx).await? {
                        self.iteration += 1;
                        continue;
                    }
                    if self.steering_pending() {
                        self.iteration += 1;
                        continue;
                    }
                    if let Some(reason) = self
                        .stop_hook_feedback(&result, &mut stop_rounds, &mut shutdown_rx)
                        .await?
                    {
                        self.conversation
                            .add_user_message(reason)
                            .context("failed to add stop feedback")?;
                        self.iteration += 1;
                        continue;
                    }
                    // Take final snapshot before completing
                    self.take_snapshot("Session complete").await?;
                    return Ok(result);
                }
                LoopDecision::Stop(reason) => {
                    return Err(ReactError::Stopped { reason });
                }
            }
        }
    }

    /// Run one user turn: iterate think → tool → observe until the model
    /// completes, stops, or a limit is hit.
    ///
    /// This is the entry point used by the TUI in interactive mode; the TUI
    /// owns the input loop and calls this once per user prompt. Iteration and
    /// elapsed-time limits are reset at the start of every turn.
    ///
    /// Unlike `run()`, this method does NOT set up signal handlers or take a
    /// session-start snapshot. The caller provides a shutdown receiver to
    /// allow interrupting the model generation.
    pub async fn run_turn(
        &mut self,
        prompt: String,
        shutdown_rx: mpsc::Receiver<()>,
    ) -> Result<LoopDecision, ReactError> {
        self.run_turn_with_images(prompt, Vec::new(), shutdown_rx)
            .await
    }

    /// Like [`run_turn`](Self::run_turn), attaching images to the user message.
    pub async fn run_turn_with_images(
        &mut self,
        prompt: String,
        images: Vec<crate::model::ImagePart>,
        shutdown_rx: mpsc::Receiver<()>,
    ) -> Result<LoopDecision, ReactError> {
        let span = tracing::info_span!("turn", model = %self.model.model_id());
        // Open before anything awaits, so a message sent right after the turn starts is kept.
        self.open_steering();
        let result = self
            .run_turn_inner(prompt, images, shutdown_rx)
            .instrument(span)
            .await;
        // Messages still in the inbox stay there for the caller (`SteerInbox::take_unsent`).
        self.close_steering();
        if let Err(e) = &result {
            self.report_failure(e);
        }
        if !matches!(result, Ok(LoopDecision::Complete(_))) {
            // Dropping the handles aborts any sub-agent still running.
            self.subagent_handles.clear();
        }
        self.emit_status().await;
        result
    }

    async fn run_turn_inner(
        &mut self,
        prompt: String,
        images: Vec<crate::model::ImagePart>,
        shutdown_rx: mpsc::Receiver<()>,
    ) -> Result<LoopDecision, ReactError> {
        if let Some(tracker) = &mut self.cost_tracker {
            tracker.start_turn();
        }
        let prompt = match self.begin_prompt(prompt).await {
            Ok(prompt) => prompt,
            Err(reason) => {
                return Ok(LoopDecision::Stop(format!(
                    "prompt blocked by hook: {reason}"
                )));
            }
        };
        // Expand @file mentions (and optional scan) into the user message
        let prompt = self.expand_prompt(&prompt).await;

        // If images were provided but the model doesn't support vision, warn and drop them.
        let images = if !images.is_empty() && !self.model.capabilities().vision {
            self.emit_log(
                LogLevel::Warn,
                format!(
                    "Model '{}' does not support image inputs; {} image(s) will be ignored",
                    self.model.model_id(),
                    images.len()
                ),
            )
            .await;
            Vec::new()
        } else {
            images
        };

        self.conversation
            .add_user_message_with_images(prompt, images)
            .context("failed to add user prompt")?;

        // Emit status update
        self.emit_status().await;

        // Limits apply per user turn, not per session.
        self.iteration = 0;
        self.start_time = Instant::now();
        self.stall.reset();
        self.output_guard.reset_turn();
        self.begin_recovery_turn().await;

        let mut shutdown_rx = shutdown_rx;
        let mut stop_rounds = 0u32;
        loop {
            self.drain_subagents().await?;
            self.prepare_iteration().await?;

            let iter_span = tracing::info_span!("iteration", n = self.iteration);
            match self.iterate(&mut shutdown_rx).instrument(iter_span).await? {
                LoopDecision::Continue => {
                    self.iteration += 1;
                    self.after_iteration(&mut shutdown_rx).await?;
                    self.take_boundary_snapshot().await?;
                    self.maybe_start_background_compaction();
                }
                decision @ LoopDecision::Complete(_) => {
                    if self.settle_subagents(&mut shutdown_rx).await? {
                        self.iteration += 1;
                        continue;
                    }
                    if self.steering_pending() {
                        self.iteration += 1;
                        continue;
                    }
                    if let LoopDecision::Complete(text) = &decision
                        && let Some(reason) = self
                            .stop_hook_feedback(text, &mut stop_rounds, &mut shutdown_rx)
                            .await?
                    {
                        self.conversation
                            .add_user_message(reason)
                            .context("failed to add stop feedback")?;
                        self.iteration += 1;
                        continue;
                    }
                    self.take_snapshot("Session complete").await?;
                    self.maybe_start_background_compaction();
                    return Ok(decision);
                }
                decision @ LoopDecision::Stop(_) => return Ok(decision),
            }
        }
    }

    /// Per-iteration preamble shared by `run` and `run_turn`: enforce limits,
    /// warn on context usage and compact if needed.
    async fn prepare_iteration(&mut self) -> Result<(), ReactError> {
        if let Some(max_iterations) = self.config.max_iterations
            && self.iteration >= max_iterations
        {
            return Err(ReactError::MaxIterations {
                max_iter: max_iterations,
            });
        }
        if let Some(max_elapsed_sec) = self.config.max_elapsed_sec
            && self.start_time.elapsed() >= Duration::from_secs(max_elapsed_sec)
        {
            return Err(ReactError::MaxElapsed { max_elapsed_sec });
        }

        // Steering lands here, between iterations: never inside a tool call/result pair,
        // and before the context is measured, so the warning and compaction count it.
        self.inject_steering().await?;

        self.announce_context_level();
        if self.conversation.warning_level() != crate::context::WarningLevel::Ok {
            self.emit_log(
                crate::events::LogLevel::Warn,
                format!(
                    "Context usage at {}% ({}/{} tokens)",
                    (self.conversation.estimated_tokens() as f64
                        / self.conversation.cap().max_tokens as f64
                        * 100.0) as u32,
                    self.conversation.estimated_tokens(),
                    self.conversation.cap().max_tokens
                ),
            )
            .await;
        }

        self.auto_compact().await;
        Ok(())
    }

    /// Announce a context warning when usage first reaches a level. Sub-agents stay quiet:
    /// their context is not the one the user is looking at.
    fn announce_context_level(&mut self) {
        let level = match self.conversation.warning_level() {
            crate::context::WarningLevel::Ok => None,
            crate::context::WarningLevel::Warning => Some(ContextWarningLevel::Warning),
            crate::context::WarningLevel::Critical | crate::context::WarningLevel::Exceeded => {
                Some(ContextWarningLevel::Critical)
            }
        };
        if let Some(level) = level
            && Some(level) > self.context_warned
            && self.delegation_depth == 0
        {
            self.emit_event(Event::context_warning(ContextWarning {
                level,
                used_tokens: self.conversation.estimated_tokens(),
                max_tokens: self.conversation.cap().max_tokens,
                ts: current_timestamp(),
            }));
        }
        // A lower level (after compaction) re-arms the warning.
        self.context_warned = level;
    }

    /// Create a shutdown channel for a turn and return the sender to the caller.
    /// The caller can use the sender to interrupt the turn (e.g., on Esc key press).
    pub fn create_turn_shutdown(&self) -> (mpsc::Sender<()>, mpsc::Receiver<()>) {
        mpsc::channel(1)
    }

    /// Run a single ReAct iteration: think → tool → observe.
    async fn iterate(
        &mut self,
        shutdown_rx: &mut mpsc::Receiver<()>,
    ) -> Result<LoopDecision, ReactError> {
        // THINK: Get model completion
        self.emit_run_meta_once();
        let call_fallback = self.native_call_fallback();
        if call_fallback {
            self.emit_log(
                LogLevel::Warn,
                "Retrying failed native tool call with simpler prompt and reduced tool set"
                    .to_string(),
            )
            .await;
        }
        let model_messages = self.build_model_messages();
        self.refresh_context_snapshot_for(&model_messages);
        let call_span = tracing::info_span!(
            "model_call",
            model = %self.model.model_id(),
            ttft_ms = tracing::field::Empty,
            prompt_tokens = tracing::field::Empty,
            completion_tokens = tracing::field::Empty,
            cache_read_tokens = tracing::field::Empty,
        );
        self.last_call = None;
        let mut response = self
            .call_model(&model_messages, shutdown_rx)
            .instrument(call_span.clone())
            .await?;
        if call_fallback {
            self.recovery.call_fallback_attempts += 1;
            self.recovery.call_fallback_pending = false;
        }
        let verdict = self.observe_output_limit().await;
        let cut_calls = if verdict == output_limit::OutputVerdict::Complete {
            Vec::new()
        } else {
            output_limit::mark_cut_tool_calls(&mut response.tool_calls)
        };
        // Canonical calls (aliased tool names, argument keys, command shapes) are what get
        // recorded, validated and approved, so the model sees the form that works.
        for call in response.tool_calls.iter_mut().flatten() {
            if self.config.fallback.normalize_tool_calls {
                self.tools.canonicalize(&mut call.name, &mut call.args);
            }
        }

        // Record model usage cost
        let cost_before = self.cost_tracker.as_ref().map(|t| t.spent_usd());
        if let Some(usage) = &response.usage {
            self.record_model_usage(usage).await;
            self.tokens_in_total += usage.prompt_tokens as u64;
            self.cache_read_tokens_total = self
                .cache_read_tokens_total
                .saturating_add(usage.cache_read_tokens as u64);
            self.tokens_out_total += usage.completion_tokens as u64;
        }
        let call_cost = match (cost_before, self.cost_tracker.as_ref()) {
            (Some(before), Some(t)) => Some(t.spent_usd() - before),
            _ => None,
        };
        if let Some(call) = self.last_call.take() {
            if let Some(u) = &response.usage {
                call_span.record("prompt_tokens", u.prompt_tokens as u64);
                call_span.record("completion_tokens", u.completion_tokens as u64);
                call_span.record("cache_read_tokens", u.cache_read_tokens as u64);
            }
            call_span.record("ttft_ms", call.ttft_ms);
            self.emit_event(Event::ModelCall(crate::events::ModelCall {
                iteration: self.iteration,
                attempt: call.attempt,
                model: self.model.model_id().to_string(),
                ttft_ms: call.ttft_ms,
                total_ms: call.total_ms,
                usage: response.usage.clone(),
                usage_estimated: call.usage_estimated,
                cost_usd: call_cost,
                stop_reason: Some(call.stop_reason.to_string()),
                error: None,
                retried: false,
                retry_limit: None,
                ts: current_timestamp(),
            }));
        }
        if self
            .collect_reports_before_completion(&response, shutdown_rx)
            .await?
        {
            return Ok(LoopDecision::Continue);
        }
        self.flush_model_events();
        // Add assistant message to conversation
        self.conversation
            .add_assistant_message_with(
                response.content.clone(),
                response.tool_calls.clone(),
                response.thinking.clone(),
                crate::model::MessageExtras {
                    reasoning: response.reasoning.clone(),
                    ..Default::default()
                },
            )
            .context("failed to add assistant message")?;

        // Anchor token estimates on what the provider actually counted.
        if let Some(usage) = &response.usage {
            self.conversation
                .record_usage(usage.prompt_tokens, usage.completion_tokens);
        }
        self.emit_status().await;

        // Emit assistant message event
        self.emit_message(Message {
            role: MessageRole::Assistant,
            content: response.content.clone(),
            tool_calls: response.tool_calls.clone(),
            tool_call_id: None,
            ts: current_timestamp(),
            thinking: response.thinking.clone(),
            extras: crate::model::MessageExtras {
                reasoning: response.reasoning.clone(),
                ..Default::default()
            },
        })
        .await;

        // If there are native tool calls, execute them. Calls cut off by the output limit are
        // never executed: the model gets an error result explaining what happened.
        if let Some(tool_calls) = response.tool_calls {
            if tool_calls.is_empty() {
                return self.finish_without_tools(&response.content, &verdict).await;
            }

            let (cut, complete): (Vec<_>, Vec<_>) = tool_calls
                .into_iter()
                .enumerate()
                .partition(|(i, _)| cut_calls.contains(i));
            let complete: Vec<_> = complete.into_iter().map(|(_, call)| call).collect();
            if !complete.is_empty() {
                self.run_tool_calls(complete, shutdown_rx).await?;
            }
            self.reject_cut_tool_calls(cut.into_iter().map(|(_, call)| call).collect(), &verdict)
                .await?;

            // After tool execution, continue to next iteration
            return output_limit::continue_unless_stopped(&verdict);
        }

        // No native tool calls. For models without native function calling,
        // try text-based tool calling: parse raw model output into tool
        // invocations, validate against schema, then execute.
        // On malformed/failed tool calls, retry with a simpler prompt and
        // reduced tool set (fallback strategy); if still failing after the
        // hard retry cap, emit an error and skip the turn.
        if !self.model.capabilities().tool_calling {
            return self
                .execute_text_tool_calls(&response.content, shutdown_rx)
                .await;
        }

        self.finish_without_tools(&response.content, &verdict).await
    }

    /// Emit an interrupted event to the event stream.
    async fn emit_interrupted(&mut self, user_initiated: bool) {
        self.emit_event(crate::events::Event::interrupted(user_initiated));
    }
}

#[cfg(test)]
mod tests;
