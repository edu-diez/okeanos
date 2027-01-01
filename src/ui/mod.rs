//! TUI module — terminal rendering per tui-design.md.
//!
//! Uses ratatui + crossterm; themes from assets/themes/.
//! Consumes the same event stream that headless/RPC mode emits (tui-design.md §7).

pub mod clipboard;
pub mod components;
#[cfg(test)]
mod golden_frames;
pub mod layout;
pub mod project;
pub mod prompt_queue;
pub mod tabs;
pub mod theme;

use crate::events::{Event, EventReceiver, EventSender, event_channel};
use crate::ui::components::welcome_screen::WelcomeAction;
use crate::ui::components::{
    AgentReportViewer, ApprovalModal, CommandAction, CommandPalette, ComposerMouse, ConfigModal,
    ConfigModalResult, ConfiguredProviderInfo, ConversationMouse, ConversationPane, FleetView,
    InputComposer, LogTailPanel, ModelPicker, ModelSource, ReasoningPicker,
    SessionsPicker, StatusBar, TierPicker, TodoPanel, WelcomeScreen,
};
use crate::ui::layout::LayoutRects;

pub use crate::ui::theme::{Theme, ThemeManager, ThemeVariant};
use anyhow::Result;
use crossterm::event::{self, Event as CrosstermEvent, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::CrosstermBackend};
use std::io::{self, IsTerminal};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// Undo/redo action from command palette.
#[derive(Debug, Clone, Copy)]
pub enum UndoRedoAction {
    Undo,
    Redo,
}

/// Compaction action from command palette.
#[derive(Debug, Clone, Copy)]
pub enum CompactionAction {
    /// Trigger manual compaction now.
    Compact,
}

/// Supplies the providers the model picker lists.
pub type ModelSourcesFn = Arc<dyn Fn() -> Vec<ModelSource> + Send + Sync>;

#[derive(Debug, Clone, Copy)]
pub enum TabAction {
    New,
    Close(usize),
    Next,
    Previous,
    Select(usize),
    List,
}

/// TUI application state for single-turn interactive mode.
pub struct TerminalApp {
    pub theme_manager: ThemeManager,
    pub layout: LayoutRects,
    sidebar_open: bool,
    pub header: components::Header,
    pub conversation: ConversationPane,
    pub todo_panel: TodoPanel,
    pub fleet_view: FleetView,
    pub report_viewer: AgentReportViewer,
    pub status_bar: StatusBar,
    /// Shared permission mode, changed with `/permissions` or Shift+Tab.
    pub permission_mode: Option<crate::harness::ModeHandle>,
    pub log_tail: LogTailPanel,
    pub approval_modal: ApprovalModal,
    pub command_palette: CommandPalette,
    pub input_composer: InputComposer,
    pub clipboard: clipboard::Clipboard,
    pub welcome_screen: WelcomeScreen,
    pub config_modal: ConfigModal,
    pub model_picker: ModelPicker,
    pub reasoning_picker: ReasoningPicker,
    pub tier_picker: TierPicker,
    pub sessions_picker: SessionsPicker,
    /// Lists the configured providers when /model opens the picker (reads the config afresh).
    model_sources: Option<ModelSourcesFn>,
    /// Lists all configured providers (primary + named) for the /provider view step.
    providers_loader: Option<Arc<dyn Fn() -> Vec<ConfiguredProviderInfo> + Send + Sync>>,
    removed_providers: Vec<String>,
    /// `model.name` of the running model, marked in the picker.
    current_model: String,
    current_reasoning: Option<String>,
    reasoning_levels: Vec<String>,
    pub config_modal_tx: mpsc::Sender<ConfigModalResult>,
    pub config_modal_rx: Option<mpsc::Receiver<ConfigModalResult>>,
    pub event_rx: EventReceiver,
    pub event_tx: EventSender,
    pub approval_tx: mpsc::Sender<crate::events::Approval>,
    pub approval_rx: Option<mpsc::Receiver<crate::events::Approval>>,
    pub answer_tx: mpsc::Sender<crate::events::Answer>,
    pub answer_rx: Option<mpsc::Receiver<crate::events::Answer>>,
    pub composer_tx: mpsc::Sender<components::ComposerSubmission>,
    pub composer_rx: Option<mpsc::Receiver<components::ComposerSubmission>>,
    /// Prompts submitted while a turn runs arrive here (M44) and wait in `queue`.
    queue_rx: mpsc::Receiver<components::ComposerSubmission>,
    queue: prompt_queue::PromptQueue,
    /// Messages for the running turn (M45) arrive here from the composer and go to `steer`.
    steer_rx: mpsc::Receiver<String>,
    /// Shared with the ReAct loop, which takes the messages at its next iteration boundary.
    steer: crate::harness::steering::SteerInbox,
    /// Channel for command palette actions
    pub palette_tx: mpsc::Sender<CommandAction>,
    pub palette_rx: mpsc::Receiver<CommandAction>,
    /// Channel for undo/redo actions
    pub undo_redo_tx: mpsc::Sender<UndoRedoAction>,
    pub undo_redo_rx: mpsc::Receiver<UndoRedoAction>,
    /// Channel for compaction actions
    pub compaction_tx: mpsc::Sender<CompactionAction>,
    pub compaction_rx: mpsc::Receiver<CompactionAction>,
    /// Latest context estimate, refreshed before each model request.
    context_snapshot: Option<Arc<std::sync::RwLock<crate::context::ContextBreakdown>>>,
    /// Session manager for log rotation (shared with harness)
    pub session_manager:
        Option<std::sync::Arc<tokio::sync::Mutex<crate::session::log::SessionManager>>>,
    pub tab_action: Option<TabAction>,
    pub tab_labels: Vec<String>,
    pub selected_tab: usize,
    pub tab_dialog: Option<tabs::TabDialog>,
    pub terminal: Terminal<CrosstermBackend<io::Stdout>>,
    terminal_owned: bool,
    pub last_tick: Instant,
    /// Folder and git branch for the composer's top border, re-read every few seconds.
    project: project::ProjectWatcher,
    pub running: bool,
    pub suspended: bool,
    pub width: u16,
    pub height: u16,
    /// Whether we're waiting for a turn to complete
    pub turn_in_progress: bool,
    /// Pending turn result from the harness
    pub pending_decision: Option<crate::harness::react::LoopDecision>,
    /// Whether a provider is configured (from config load or config save)
    pub provider_configured: bool,
    /// Set when the configuration modal saved a provider (see `take_provider_reload`).
    provider_reload_requested: bool,
    /// Shutdown sender for the current turn (to interrupt model generation)
    pub turn_shutdown_tx: Option<mpsc::Sender<()>>,
    /// Debounce image paste so a Windows Ctrl+V press+release does not attach twice.
    last_image_paste_at: Option<Instant>,
}

impl TerminalApp {
    /// Create a new TerminalApp with the given theme variant, optional session manager, and markdown render mode.
    pub fn new(
        theme_variant: ThemeVariant,
        session_manager: Option<
            std::sync::Arc<tokio::sync::Mutex<crate::session::log::SessionManager>>,
        >,
        snapshots_enabled: bool,
        #[cfg(feature = "markdown")] render_mode: crate::ui::components::markdown::RenderMode,
    ) -> Result<Self> {
        Self::create(
            theme_variant,
            session_manager,
            snapshots_enabled,
            #[cfg(feature = "markdown")]
            render_mode,
            true,
        )
    }

    /// Build another session without taking ownership of terminal initialization.
    pub fn new_session(
        theme_variant: ThemeVariant,
        session_manager: Option<Arc<tokio::sync::Mutex<crate::session::SessionManager>>>,
        snapshots_enabled: bool,
        #[cfg(feature = "markdown")] render_mode: crate::ui::components::markdown::RenderMode,
    ) -> Result<Self> {
        Self::create(
            theme_variant,
            session_manager,
            snapshots_enabled,
            #[cfg(feature = "markdown")]
            render_mode,
            false,
        )
    }

    fn create(
        theme_variant: ThemeVariant,
        session_manager: Option<Arc<tokio::sync::Mutex<crate::session::SessionManager>>>,
        snapshots_enabled: bool,
        #[cfg(feature = "markdown")] render_mode: crate::ui::components::markdown::RenderMode,
        initialize: bool,
    ) -> Result<Self> {
        let theme_manager = ThemeManager::new(theme_variant)?;
        let theme = theme_manager.current();

        // Initialize crossterm backend
        let backend = CrosstermBackend::new(io::stdout());
        let terminal = if initialize {
            Terminal::new(backend)
        } else {
            let (width, height) = crossterm::terminal::size().unwrap_or((80, 24));
            Terminal::with_options(
                backend,
                ratatui::TerminalOptions {
                    viewport: ratatui::Viewport::Fixed(ratatui::layout::Rect::new(
                        0, 0, width, height,
                    )),
                },
            )
        }
        .map_err(|e| anyhow::anyhow!("failed to create terminal backend: {}", e))?;

        // Enable raw mode and alternate screen
        // Check if stdout is a TTY first for better error message
        if initialize && !io::stdout().is_terminal() {
            return Err(anyhow::anyhow!(
                "stdout is not a TTY (is it redirected?). Interactive TUI requires a real terminal."
            ));
        }
        if initialize {
            crossterm::terminal::enable_raw_mode()
                .map_err(|e| anyhow::anyhow!("failed to enable raw mode: {}", e))?;
            crossterm::execute!(io::stdout(), crossterm::terminal::EnterAlternateScreen)
                .map_err(|e| anyhow::anyhow!("failed to enter alternate screen: {}", e))?;
            crossterm::execute!(io::stdout(), crossterm::event::EnableMouseCapture)
                .map_err(|e| anyhow::anyhow!("failed to enable mouse capture: {}", e))?;
            set_bracketed_paste(true);
        }

        // Get initial terminal size
        let (width, height) = crossterm::terminal::size().unwrap_or((80, 24));

        // Create event channel (shared with harness)
        let (event_tx, event_rx) = event_channel();
        let (approval_tx, approval_rx) = mpsc::channel(16);
        let (answer_tx, answer_rx) = mpsc::channel(16);
        let (composer_tx, composer_rx) = mpsc::channel(16);
        let (queue_tx, queue_rx) = mpsc::channel(16);
        let (steer_tx, steer_rx) = mpsc::channel(16);
        let (palette_tx, palette_rx) = mpsc::channel(16);
        let (undo_redo_tx, undo_redo_rx) = mpsc::channel(16);
        let (compaction_tx, compaction_rx) = mpsc::channel(16);

        // Create layout
        let area = ratatui::layout::Rect::new(0, 0, width, height);
        let layout = LayoutRects::new(area, &theme);

        // Create components
        #[cfg(feature = "markdown")]
        let mut conversation = ConversationPane::new(theme.clone());
        #[cfg(not(feature = "markdown"))]
        let conversation = ConversationPane::new(theme.clone());
        #[cfg(feature = "markdown")]
        let mut report_viewer = AgentReportViewer::new(theme.clone());
        #[cfg(not(feature = "markdown"))]
        let report_viewer = AgentReportViewer::new(theme.clone());
        #[cfg(feature = "markdown")]
        {
            conversation.set_render_mode(render_mode);
            report_viewer.set_render_mode(render_mode);
        }
        let todo_panel = TodoPanel::new(theme.clone());
        let fleet_view = FleetView::new(theme.clone());
        let status_bar = StatusBar::new(theme.clone());
        let log_tail = LogTailPanel::new(theme.clone());
        let approval_modal = ApprovalModal::new(theme.clone());
        let command_palette = CommandPalette::new(theme.clone(), snapshots_enabled);
        let input_composer = InputComposer::new(theme.clone());
        let welcome_screen =
            WelcomeScreen::new(theme.clone(), env!("CARGO_PKG_VERSION").to_string());
        let config_modal = ConfigModal::new(theme.clone());
        let (config_modal_tx, config_modal_rx) = mpsc::channel(16);

        // Set up command palette callback
        let mut command_palette = command_palette;
        let palette_tx_clone = palette_tx.clone();
        command_palette.on_execute(move |action| {
            let _ = palette_tx_clone.try_send(action);
        });

        // Set up input composer callback
        let mut input_composer = input_composer;
        input_composer.on_submit(composer_tx.clone());
        input_composer.on_queue(queue_tx.clone());
        input_composer.on_steer(steer_tx);
        input_composer.on_command(palette_tx.clone());
        input_composer.on_answer(answer_tx.clone());
        let project = project::ProjectWatcher::new(std::env::current_dir().unwrap_or_default());
        input_composer.set_project(project.info().clone());

        Ok(Self {
            theme_manager,
            layout,
            sidebar_open: false,
            header: components::Header::new(theme.clone()),
            conversation,
            todo_panel,
            fleet_view,
            report_viewer,
            status_bar,
            permission_mode: None,
            log_tail,
            approval_modal,
            command_palette,
            input_composer,
            clipboard: clipboard::Clipboard::new(),
            welcome_screen,
            config_modal,
            model_picker: ModelPicker::new(theme.clone()),
            reasoning_picker: ReasoningPicker::new(theme.clone()),
            tier_picker: TierPicker::new(theme.clone()),
            sessions_picker: SessionsPicker::new(theme.clone()),
            model_sources: None,
            providers_loader: None,
            removed_providers: Vec::new(),
            current_model: String::new(),
            current_reasoning: None,
            reasoning_levels: Vec::new(),
            config_modal_tx,
            config_modal_rx: Some(config_modal_rx),
            event_rx,
            event_tx,
            approval_tx,
            approval_rx: Some(approval_rx),
            answer_tx,
            answer_rx: Some(answer_rx),
            composer_tx,
            composer_rx: Some(composer_rx),
            queue_rx,
            queue: prompt_queue::PromptQueue::default(),
            steer_rx,
            steer: crate::harness::steering::SteerInbox::default(),
            palette_tx,
            palette_rx,
            undo_redo_tx,
            undo_redo_rx,
            compaction_tx,
            compaction_rx,
            context_snapshot: None,
            session_manager,
            tab_action: None,
            tab_labels: Vec::new(),
            selected_tab: 0,
            tab_dialog: None,
            terminal,
            terminal_owned: initialize,
            last_tick: Instant::now(),
            project,
            running: true,
            suspended: false,
            width,
            height,
            turn_in_progress: false,
            pending_decision: None,
            provider_configured: false,
            provider_reload_requested: false,
            turn_shutdown_tx: None,
            last_image_paste_at: None,
        })
    }

    /// Get the event sender for the harness to emit events.
    pub fn event_sender(&self) -> EventSender {
        self.event_tx.clone()
    }

    /// Bind the initial interactive tab to its isolated event and response channels.
    pub fn set_session_channels(
        &mut self,
        event_tx: EventSender,
        event_rx: EventReceiver,
        approval_tx: mpsc::Sender<crate::events::Approval>,
        approval_rx: mpsc::Receiver<crate::events::Approval>,
        answer_tx: mpsc::Sender<crate::events::Answer>,
        answer_rx: mpsc::Receiver<crate::events::Answer>,
    ) {
        self.event_tx = event_tx;
        self.event_rx = event_rx;
        self.approval_tx = approval_tx;
        self.approval_rx = Some(approval_rx);
        self.answer_tx = answer_tx;
        self.answer_rx = Some(answer_rx);
    }

    pub fn inherit_session_preferences(&mut self, previous: &Self) {
        if let Some(sources) = &previous.model_sources {
            self.set_model_sources(sources.clone());
        }
        if let Some(loader) = &previous.providers_loader {
            self.set_providers_loader(loader.clone());
        }
    }

    pub fn take_removed_providers(&mut self) -> Vec<String> {
        std::mem::take(&mut self.removed_providers)
    }

    pub fn refresh_model_sources(&mut self) {
        if let Some(loader) = &self.model_sources {
            let sources = loader();
            self.set_config_status(!sources.is_empty(), Some(self.get_current_model()));
            self.status_bar.set_model_sources(sources);
        }
    }

    pub fn set_workspace(&mut self, cwd: std::path::PathBuf, project_name: Option<String>) {
        self.project = project::ProjectWatcher::with_name(cwd, project_name);
        self.input_composer.set_project(self.project.info().clone());
    }

    pub fn swap_terminal(&mut self, other: &mut Self) -> Result<()> {
        let area = ratatui::layout::Rect::new(0, 0, other.width, other.height);
        let result = exchange_and_resize(
            &mut self.terminal,
            &mut other.terminal,
            &mut self.terminal_owned,
            &mut other.terminal_owned,
            area,
        );
        self.resize_view(area.width, area.height);
        result?;
        
        // NOTE: We do NOT swap input_composer state here - it's handled by select()
        // We do NOT swap answer_tx/rx or turn_shutdown_tx - each TerminalApp keeps its own
        // so that background tasks and answer routing in other tabs are not affected when switching.
        
        Ok(())
    }

    /// Get the approval sender for the harness to send approval decisions.
    pub fn approval_sender(&self) -> mpsc::Sender<crate::events::Approval> {
        self.approval_tx.clone()
    }

    /// Take the approval receiver for the harness to receive approval requests.
    pub fn take_approval_receiver(&mut self) -> Option<mpsc::Receiver<crate::events::Approval>> {
        self.approval_rx.take()
    }

    /// Take the receiver the harness waits on for answers to the model's questions.
    pub fn take_answer_receiver(&mut self) -> Option<mpsc::Receiver<crate::events::Answer>> {
        self.answer_rx.take()
    }

    /// Get the composer receiver for receiving user prompts and attached images.
    pub fn take_composer_receiver(
        &mut self,
    ) -> Option<mpsc::Receiver<components::ComposerSubmission>> {
        self.composer_rx.take()
    }

    /// Check if a turn is in progress.
    pub fn is_turn_in_progress(&self) -> bool {
        self.turn_in_progress
    }

    /// Set the turn in progress state.
    pub fn set_turn_in_progress(&mut self, in_progress: bool) {
        self.turn_in_progress = in_progress;
        self.input_composer.set_busy(in_progress);
    }

    /// The inbox the ReAct loop reads steering messages from (`ReactLoop::with_steering`).
    pub fn steer_inbox(&self) -> crate::harness::steering::SteerInbox {
        self.steer.clone()
    }

    /// Move prompts submitted during the turn from the composer's channel into the queue
    /// and show them.
    fn drain_queue_input(&mut self) {
        let before = self.queue.len();
        while let Ok(prompt) = self.queue_rx.try_recv() {
            self.queue.push(prompt);
        }
        if self.queue.len() != before {
            self.sync_queue();
        }
    }

    /// Hand messages typed for the running turn to the loop's inbox. One the inbox refuses
    /// (the turn just ended, or too many are waiting) is not lost: it goes to the front of
    /// the queue and is sent as the next prompt.
    fn drain_steer_input(&mut self) {
        let mut missed = Vec::new();
        while let Ok(message) = self.steer_rx.try_recv() {
            if self.steer.send(&message).is_err() {
                missed.push(message);
            }
        }
        if !missed.is_empty() {
            self.queue.push_front_all(missed);
            self.sync_queue();
        }
        self.sync_steering();
    }

    /// Show the steering messages the turn has not picked up yet.
    fn sync_steering(&mut self) {
        let pending = self.steer.pending();
        self.input_composer.set_steering(pending.len());
        self.conversation.set_steering(pending);
    }

    /// After a turn: steering messages it never picked up (it ended or was cancelled first)
    /// wait at the front of the queue, so they are neither lost nor sent out of order.
    fn reclaim_unsent_steering(&mut self) {
        self.drain_steer_input();
        let unsent = self.steer.take_unsent();
        if !unsent.is_empty() {
            self.queue.push_front_all(unsent);
            self.sync_queue();
        }
        self.sync_steering();
    }

    /// Show the queue in the conversation and the composer's hint row.
    fn sync_queue(&mut self) {
        self.input_composer.set_queued(self.queue.len());
        self.conversation
            .set_queued(self.queue.iter().map(|s| s.text.clone()).collect());
    }

    /// Number of prompts waiting for the turn to end (or for the user, when held).
    pub fn queued_len(&self) -> usize {
        self.queue.len()
    }

    /// Whether the queue is kept back until the user releases it.
    pub fn queue_held(&self) -> bool {
        self.queue.is_held()
    }

    /// The oldest queued prompt, once the turn has ended normally (or the user released the
    /// queue). The caller runs it as a normal turn.
    pub fn take_next_queued(&mut self) -> Option<components::ComposerSubmission> {
        self.drain_queue_input();
        let prompt = self.queue.next(self.turn_in_progress);
        if prompt.is_some() {
            self.sync_queue();
        }
        prompt
    }

    /// Drop every queued prompt.
    fn clear_queue(&mut self) -> usize {
        self.drain_queue_input();
        let dropped = self.queue.clear();
        self.sync_queue();
        dropped
    }

    /// Take the newest queued prompt back into the composer to edit it.
    fn recall_queued(&mut self) -> bool {
        self.drain_queue_input();
        let Some(prompt) = self.queue.recall() else {
            return false;
        };
        self.sync_queue();
        self.input_composer
            .set_input_with_images(&prompt.text, prompt.images);
        true
    }
    /// Say that `command` waits for the turn to end.
    async fn refuse_during_turn(&mut self, command: &str) {
        let message = format!("{command} is available when the turn ends.");
        self.input_composer.set_error(message.clone());
        self.emit_log(crate::events::LogLevel::Warn, message).await;
    }

    /// Set the pending turn decision.
    pub fn set_pending_decision(&mut self, decision: crate::harness::react::LoopDecision) {
        self.pending_decision = Some(decision);
    }

    /// Take the pending turn decision.
    pub fn take_pending_decision(&mut self) -> Option<crate::harness::react::LoopDecision> {
        self.pending_decision.take()
    }

    /// Get a reference to the pending turn decision.
    pub fn pending_decision(&self) -> Option<&crate::harness::react::LoopDecision> {
        self.pending_decision.as_ref()
    }

    /// Share the policy's permission mode with the TUI.
    pub fn set_permission_mode(&mut self, handle: crate::harness::ModeHandle) {
        self.status_bar.set_permission_mode(handle.clone());
        self.permission_mode = Some(handle);
    }

    fn apply_permission_mode(&mut self, mode: crate::harness::PermissionMode) {
        if let Some(handle) = &self.permission_mode {
            handle.set(mode);
            if !self.turn_in_progress {
                self.input_composer
                    .set_error(format!("Permission mode: {mode}"));
            }
        }
    }

    /// Set provider/model configuration status for welcome screen.
    pub fn set_config_status(&mut self, provider_configured: bool, model_name: Option<String>) {
        self.provider_configured = provider_configured;
        self.header.set_connected(provider_configured);
        self.welcome_screen
            .set_config_status(provider_configured, model_name);
        // Update composer placeholder based on config state
        if provider_configured {
            self.input_composer
                .set_placeholder("Type your prompt…".to_string());
        } else {
            self.input_composer
                .set_placeholder("Describe what you want to do…".to_string());
        }
    }

    /// Handle a config save event: mark provider configured and update UI.
    pub fn on_config_saved(&mut self, saved: &crate::events::ConfigSaved) {
        self.provider_configured = true;
        self.header.set_connected(true);
        self.provider_reload_requested = true;
        self.welcome_screen.set_config_status(true, None);
        self.welcome_screen.hide();
        if let Some(sources) = &self.model_sources {
            self.status_bar.set_model_sources(sources());
        }
        // Update the status bar model immediately so it doesn't keep showing
        // "mock-model" while waiting for the provider reload to round-trip.
        self.set_current_model(&saved.model);
        self.input_composer
            .set_placeholder("Type your prompt…".to_string());
    }

    /// Whether a provider was saved since the last call; the owner of the ReAct loop
    /// should then reload the configuration and swap in the new model.
    pub fn take_provider_reload(&mut self) -> bool {
        std::mem::take(&mut self.provider_reload_requested)
    }

    /// Provide the providers `/model` lists; called each time the picker opens.
    pub fn set_model_sources(&mut self, sources: ModelSourcesFn) {
        self.status_bar.set_model_sources(sources());
        self.model_sources = Some(sources);
    }

    /// Provide all configured providers for the `/provider` view step.
    pub fn set_providers_loader(
        &mut self,
        loader: Arc<dyn Fn() -> Vec<ConfiguredProviderInfo> + Send + Sync>,
    ) {
        self.providers_loader = Some(loader);
    }

    /// Record the running model's `model.name` (marked in the `/model` picker).
    pub fn set_current_model(&mut self, name: &str) {
        self.current_model = name.to_string();
        self.status_bar.set_current_model(name);
    }

    /// Get the current model name.
    pub fn get_current_model(&self) -> String {
        self.current_model.clone()
    }

    pub fn current_reasoning(&self) -> Option<&str> {
        self.current_reasoning.as_deref()
    }

    pub fn set_reasoning_options(
        &mut self,
        model: &str,
        levels: Vec<String>,
        current: Option<String>,
    ) {
        self.set_current_model(model);
        self.reasoning_levels = levels;
        self.current_reasoning = current;
    }

    pub fn set_context_snapshot(
        &mut self,
        snapshot: Arc<std::sync::RwLock<crate::context::ContextBreakdown>>,
    ) {
        self.status_bar.set_context_snapshot(snapshot.clone());
        self.context_snapshot = Some(snapshot);
    }

    fn toggle_sidebar(&mut self) {
        if !self.layout.sidebar_available {
            self.input_composer.set_error(
                "Sidebar requires a terminal at least 100 columns wide and 25 rows tall".into(),
            );
            return;
        }
        self.sidebar_open = !self.sidebar_open;
        self.layout = LayoutRects::with_sidebar(
            ratatui::layout::Rect::new(0, 0, self.width, self.height),
            &self.theme_manager.current(),
            self.sidebar_open,
        );
    }

    /// The `model.name` picked in `/model` since the last call; the owner of the ReAct loop
    /// should then switch to it.
    pub fn take_model_switch(&mut self) -> Option<String> {
        self.model_picker.take_selection()
    }

    pub fn take_reasoning_selection(&mut self) -> Option<String> {
        self.reasoning_picker.take_selection()
    }

    pub fn take_tier_selection(&mut self) -> Option<Option<crate::model::ModelTier>> {
        self.tier_picker.take_selection()
    }

    /// The session id picked in `/sessions` since the last call; the owner of the ReAct loop
    /// should then restore it and call [`TerminalApp::show_restored_session`].
    pub fn take_session_restore(&mut self) -> Option<String> {
        self.sessions_picker.take_selection()
    }

    /// Open the sessions picker (`/sessions`): the project's earlier sessions that have a
    /// user prompt, newest first, without the running one.
    pub async fn open_sessions_picker(&mut self) {
        use crate::events::LogLevel;
        if self.turn_in_progress {
            self.refuse_during_turn("/sessions").await;
            return;
        }
        let Some(manager) = self.session_manager.clone() else {
            self.emit_log(LogLevel::Warn, "Sessions are not available here.".into())
                .await;
            return;
        };
        let listed = {
            let manager = manager.lock().await;
            let current = manager.current_session_id().map(str::to_string);
            manager.list_sessions().map(|sessions| {
                sessions
                    .into_iter()
                    .filter(|s| !s.preview.is_empty() && Some(&s.id) != current.as_ref())
                    .collect::<Vec<_>>()
            })
        };
        match listed {
            Ok(sessions) if sessions.is_empty() => {
                self.emit_log(
                    LogLevel::Info,
                    "No earlier sessions for this project.".into(),
                )
                .await;
            }
            Ok(sessions) => {
                let name = self.project.info().name.clone();
                self.sessions_picker
                    .show(&name, &sessions, current_timestamp());
            }
            Err(error) => {
                self.emit_log(LogLevel::Error, format!("Could not list sessions: {error}"))
                    .await;
            }
        }
    }

    /// Show a restored session: the conversation pane is redrawn from its `events`, the todo
    /// panel shows `todos` and the sub-agent list is emptied.
    pub fn show_restored_session(&mut self, events: &[Event], todos: Vec<crate::events::Todo>) {
        self.conversation.reset();
        self.conversation.load_events(events);
        self.todo_panel.replace(todos);
        self.fleet_view.clear();
        self.report_viewer.hide();
        self.welcome_screen.hide();
    }

    /// Open the model picker (`/model`).
    pub async fn open_model_picker(&mut self) {
        use crate::events::LogLevel;
        if self.turn_in_progress {
            self.refuse_during_turn("/model").await;
            return;
        }
        let sources = self.model_sources.as_ref().map(|f| f()).unwrap_or_default();
        if sources.is_empty() {
            self.emit_log(
                LogLevel::Warn,
                "No provider with an API key is configured. Use /provider to add one.".to_string(),
            )
            .await;
            return;
        }
        self.status_bar.set_model_sources(sources.clone());
        self.model_picker.show(sources, &self.current_model);
    }

    /// After a `/model` switch, let the user pick a thinking level right away when the
    /// new model lists any. Esc keeps the current choice.
    pub fn offer_reasoning_picker(&mut self) {
        if self.turn_in_progress || self.reasoning_levels.is_empty() {
            return;
        }
        self.reasoning_picker.show(
            &self.current_model,
            &self.reasoning_levels,
            self.current_reasoning.as_deref(),
        );
    }

    /// Open the tier picker (`/tier`).
    pub async fn open_tier_picker(&mut self) {
        if self.turn_in_progress {
            self.refuse_during_turn("/tier").await;
            return;
        }
        // Get current tier from the loop
        let current_tier = self.get_current_tier();
        self.tier_picker
            .show(&self.get_current_model(), current_tier);
    }

    /// Offer the tier picker for the current model with a guessed tier (no benchmark rank).
    /// Returns false during a turn, so the caller can offer it again later.
    pub fn offer_tier_picker(&mut self, suggested: crate::model::ModelTier) -> bool {
        if self.turn_in_progress {
            return false;
        }
        self.tier_picker.offer(&self.get_current_model(), suggested);
        true
    }

    fn get_current_tier(&self) -> Option<crate::model::ModelTier> {
        self.status_bar.current_tier_override()
    }

    async fn open_reasoning_picker(&mut self) {
        use crate::events::LogLevel;
        if self.turn_in_progress {
            self.refuse_during_turn("/thinking").await;
            return;
        }
        if self.reasoning_levels.is_empty() {
            self.emit_log(
                LogLevel::Warn,
                format!(
                    "No reasoning levels are known for {}: the provider's model list does not report them. List them under [models.\"{}\"] reasoning_levels in your config.",
                    self.current_model, self.current_model
                ),
            )
            .await;
            return;
        }
        self.reasoning_picker.show(
            &self.current_model,
            &self.reasoning_levels,
            self.current_reasoning.as_deref(),
        );
    }

    /// Check if welcome screen is visible.
    pub fn welcome_screen_visible(&self) -> bool {
        self.welcome_screen.is_visible()
    }

    /// Check if config modal is visible.
    pub fn config_modal_visible(&self) -> bool {
        self.config_modal.is_visible()
    }

    /// Open the configuration modal (stepper form for provider setup).
    pub fn open_config_modal(&mut self) {
        self.config_modal
            .set_result_tx(self.config_modal_tx.clone());
        if let Some(loader) = &self.providers_loader {
            self.config_modal.set_providers_loader(loader.clone());
        }
        self.config_modal.show();
        // Emit config_modal open event
        let _ = self.event_tx.send(crate::events::Event::config_modal(
            crate::events::ConfigModalAction::Open,
            Some(1),
            None,
        ));
    }

    /// Check for and handle config modal results (saved/cancelled).
    pub fn check_config_modal_result(&mut self) {
        if let Some(ref mut rx) = self.config_modal_rx
            && let Ok(result) = rx.try_recv()
        {
            match result {
                ConfigModalResult::Saved { path, data } => {
                    let provider_kind = data
                        .provider_kind
                        .as_ref()
                        .map(|p| p.label().to_string())
                        .unwrap_or_default();
                    let saved = crate::events::ConfigSaved {
                        path: path.to_string_lossy().to_string(),
                        provider_kind: provider_kind.clone(),
                        model: data.model_name(),
                        base_url: data.base_url.clone(),
                    };
                    let _ = self.event_tx.send(crate::events::Event::config_saved(
                        saved.path.clone(),
                        saved.provider_kind.clone(),
                        saved.model.clone(),
                        saved.base_url.clone(),
                    ));
                    // `handle_events` applies the event (`on_config_saved`) on the next pass.
                }
                ConfigModalResult::Cancelled => {
                    // Modal cancelled, no state change needed
                }
                ConfigModalResult::ProviderRemoved { name, .. } => {
                    self.removed_providers.push(name);
                    self.refresh_model_sources();
                }
            }
        }
    }

    /// Get a reference to the welcome screen for rendering.
    pub fn welcome_screen(&self) -> &WelcomeScreen {
        &self.welcome_screen
    }

    /// Get the current theme.
    pub fn current_theme(&self) -> Arc<Theme> {
        self.theme_manager.current()
    }

    /// Drain pending harness events and command-palette actions into the UI. For callers
    /// that own the ReAct loop themselves (the interactive mode), once per frame.
    pub async fn process_pending(&mut self) {
        self.config_modal.poll_models();
        self.model_picker.poll();
        self.drain_queue_input();
        self.drain_steer_input();
        self.handle_events().await;
        // A message the loop just took is now a `user` row; drop its pending row.
        self.sync_steering();
        while let Ok(action) = self.palette_rx.try_recv() {
            self.handle_command_action(action).await;
        }
    }

    /// Called when a turn completes.
    pub async fn on_turn_complete(&mut self) {
        if let Some(decision) = self.take_pending_decision() {
            self.set_turn_in_progress(false);
            self.approval_modal.hide();
            self.input_composer.hide_question();
            self.drain_queue_input();
            self.reclaim_unsent_steering();

            match decision {
                // The final answer is already in the conversation; nothing to add. The
                // oldest queued prompt goes next.
                crate::harness::react::LoopDecision::Continue
                | crate::harness::react::LoopDecision::Complete(_) => self.queue.turn_ended(true),
                crate::harness::react::LoopDecision::Stop(reason) => {
                    // A cancelled or failed turn does not send the queue: the user decides.
                    self.queue.turn_ended(false);
                    self.emit_log(
                        crate::events::LogLevel::Warn,
                        format!("Loop stopped: {}", reason),
                    )
                    .await;
                    if self.queue.is_held() {
                        self.input_composer.set_error(format!(
                            "{} queued: Enter sends the next, ↑ edits, Esc clears",
                            self.queue.len()
                        ));
                    }
                }
            }
        }
    }

    /// Emit a log event.
    pub async fn emit_log(&self, level: crate::events::LogLevel, message: String) {
        let event = crate::events::Event::Log(crate::events::Log { level, message });
        let _ = self.event_tx.send(event);
    }

    /// Tick animations.
    pub fn tick(&mut self) {
        let now = Instant::now();
        if now.duration_since(self.last_tick) >= Duration::from_millis(50) {
            self.conversation.tick();
            self.input_composer.tick();
            self.last_tick = now;
        }
        if let Some(info) = self.project.poll(now) {
            self.input_composer.set_project(info.clone());
        }
    }

    /// Cleanup terminal state.
    pub fn cleanup(&mut self) -> Result<()> {
        if !self.terminal_owned {
            return Ok(());
        }
        self.terminal_owned = false;
        set_bracketed_paste(false);
        let mouse = crossterm::execute!(io::stdout(), crossterm::event::DisableMouseCapture);
        let screen = crossterm::execute!(io::stdout(), crossterm::terminal::LeaveAlternateScreen);
        let raw = crossterm::terminal::disable_raw_mode();
        let cursor = self.terminal.show_cursor();
        mouse.and(screen).and(raw).and(cursor)?;
        Ok(())
    }

    /// Run the TUI event loop (single-turn architecture).
    pub async fn run(&mut self) -> Result<()> {
        while self.running {
            // Handle crossterm events
            if event::poll(Duration::from_millis(16))? {
                match event::read()? {
                    CrosstermEvent::Key(key)
                        if key.kind != crossterm::event::KeyEventKind::Release
                            || clipboard::is_paste_key(key) =>
                    {
                        if self.handle_key(key).await? {
                            continue;
                        }
                    }
                    CrosstermEvent::Mouse(mouse) => self.handle_mouse(mouse).await,
                    CrosstermEvent::Paste(text) => self.handle_paste(&text),
                    CrosstermEvent::Resize(w, h) => self.handle_resize(w, h)?,
                    _ => {}
                }
            }

            // Check for composer input (user submitted a prompt)
            if let Some(ref mut rx) = self.composer_rx
                && let Ok(submission) = rx.try_recv()
            {
                self.handle_user_prompt(submission.text, submission.images)
                    .await;
            }

            // Check for command palette actions
            if let Ok(action) = self.palette_rx.try_recv() {
                self.handle_command_action(action).await;
            }

            // Handle events from the harness
            self.handle_events().await;

            // Check for completed turn
            if self.turn_in_progress && self.pending_decision.is_some() {
                self.on_turn_complete().await;
            }

            // Tick animations
            self.tick();

            // Render
            let theme = self.theme_manager.current();
            self.terminal.draw(|frame| {
                Self::render_ui(
                    frame,
                    &self.layout,
                    &mut self.header,
                    &mut self.conversation,
                    &mut self.todo_panel,
                    &mut self.fleet_view,
                    &mut self.status_bar,
                    &mut self.log_tail,
                    &self.approval_modal,
                    &self.command_palette,
                    &mut self.input_composer,
                    &self.welcome_screen,
                    &self.config_modal,
                    &self.model_picker,
                    &self.reasoning_picker,
                    &self.tier_picker,
                    &self.sessions_picker,
                    &mut self.report_viewer,
                    &theme,
                    None,
                )
            })?;

            // Cap frame rate
            tokio::time::sleep(Duration::from_millis(16)).await;
        }

        // Cleanup
        self.cleanup()?;
        Ok(())
    }

    /// Handle a user prompt from the input composer.
    async fn handle_user_prompt(&mut self, prompt: String, images: Vec<crate::model::ImagePart>) {
        // Hide welcome screen on first user input
        if self.welcome_screen.is_visible() {
            self.welcome_screen.hide();
        }

        // Emit user message event
        let user_msg = crate::events::Message {
            role: crate::events::MessageRole::User,
            content: prompt.clone(),
            tool_calls: None,
            tool_call_id: None,
            ts: current_timestamp(),
            thinking: None,
            extras: crate::model::MessageExtras {
                images: images.clone(),
                ..Default::default()
            },
        };
        let _ = self.event_tx.send(crate::events::Event::Message(user_msg));

        // Mark turn as in progress
        self.set_turn_in_progress(true);
    }

    /// Handle pasted text (bracketed paste). Goes to the overlay that takes text, else the
    /// composer when it is accepting input.
    ///
    /// An empty paste is the signal some terminals send when the clipboard holds
    /// non-text content (typically an image); we then read the image ourselves.
    pub fn handle_paste(&mut self, text: &str) {
        if self.tab_dialog.is_some() || self.report_viewer.is_visible() {
            return;
        }
        if text.is_empty() {
            if let Some(image) = self.clipboard_image_with_retry() {
                self.handle_image_paste(image);
            }
            return;
        }
        if self.config_modal.is_visible() {
            self.config_modal.paste(text);
        } else if self.model_picker.is_visible() {
            self.model_picker.paste(text);
        } else if self.reasoning_picker.is_visible()
            || self.tier_picker.is_visible()
            || self.sessions_picker.is_visible()
        {
            let _ = text;
        } else if self.input_composer.is_showing_question() && !self.command_palette.is_visible() {
            self.input_composer.paste(text);
        } else if !self.welcome_screen.is_visible()
            && !self.approval_modal.is_visible()
            && !self.command_palette.is_visible()
            && !self.status_bar.is_popup_open()
        {
            self.input_composer.paste(text);
        }
    }

    /// Paste text or an image from the system clipboard (Ctrl+V / Shift+Insert / right-click).
    ///
    /// Prefers an image when both are present so a screenshot that also carries
    /// incidental text (HTML/URL) still attaches as `[Image N]`.
    pub fn paste_from_clipboard(&mut self) {
        if let Some(image) = self.clipboard_image_with_retry() {
            self.handle_image_paste(image);
        } else if let Some(text) = self.clipboard.get_text() {
            self.handle_paste(&text);
        }
    }

    /// Read a clipboard image, retrying briefly when the terminal still holds the lock
    /// (common on Windows right as Ctrl+V is handled).
    fn clipboard_image_with_retry(&mut self) -> Option<crate::model::ImagePart> {
        for attempt in 0..4 {
            if let Some(image) = self.clipboard.get_image() {
                return Some(image);
            }
            if attempt + 1 < 4 {
                std::thread::sleep(Duration::from_millis(15));
            }
        }
        None
    }

    /// Paste an image into the composer only when no modal or overlay is active.
    pub fn handle_image_paste(&mut self, image: crate::model::ImagePart) {
        // Press+release (or a retried read) can fire twice; skip a duplicate chord.
        if self
            .last_image_paste_at
            .is_some_and(|t| t.elapsed() < Duration::from_millis(400))
        {
            return;
        }
        if !self.welcome_screen.is_visible()
            && !self.config_modal.is_visible()
            && !self.model_picker.is_visible()
            && !self.reasoning_picker.is_visible()
            && !self.tier_picker.is_visible()
            && !self.sessions_picker.is_visible()
            && !self.report_viewer.is_visible()
            && !self.input_composer.is_showing_question()
            && !self.approval_modal.is_visible()
            && !self.command_palette.is_visible()
            && !self.status_bar.is_popup_open()
        {
            self.last_image_paste_at = Some(Instant::now());
            self.input_composer.paste_image(image);
        }
    }

    async fn copy_to_clipboard(&mut self, text: &str) {
        let (level, message) = match self.clipboard.set_text(text) {
            Ok(()) => (
                crate::events::LogLevel::Info,
                format!("Copied {} characters", text.chars().count()),
            ),
            Err(e) => (crate::events::LogLevel::Warn, e),
        };
        self.emit_log(level, message).await;
    }

    /// Handle a mouse event. Routing mirrors `handle_key`: overlays capture input first;
    /// otherwise the wheel scrolls the conversation.
    pub async fn handle_mouse(&mut self, mouse: crossterm::event::MouseEvent) {
        if let Some(dialog) = &mut self.tab_dialog {
            dialog.handle_mouse(mouse);
            return;
        }
        if mouse.row == 1
            && !self.report_viewer.is_visible()
            && !self.tab_labels.is_empty()
            && matches!(
                mouse.kind,
                MouseEventKind::Down(crossterm::event::MouseButton::Left)
                    | MouseEventKind::Down(crossterm::event::MouseButton::Middle)
            )
        {
            if self.width < 100 {
                self.tab_action = Some(TabAction::List);
                return;
            }
            let width = (self.width as usize / (self.tab_labels.len() + 1)).clamp(4, 24);
            let index = mouse.column as usize / width;
            let is_middle = matches!(
                mouse.kind,
                MouseEventKind::Down(crossterm::event::MouseButton::Middle)
            );
            // The close button " ×" occupies the last two cells of each tab slot.
            let close_start = index * width + width.saturating_sub(2);
            let is_close = mouse.column as usize >= close_start;
            self.tab_action = Some(
                if (is_middle || is_close) && index < self.tab_labels.len() {
                    TabAction::Close(index)
                } else if index < self.tab_labels.len() {
                    TabAction::Select(index)
                } else {
                    TabAction::New
                },
            );
            return;
        }
        use crossterm::event::MouseEventKind;

        self.conversation.update_hover(mouse.column, mouse.row);
        if self.config_modal.is_visible() {
            self.config_modal
                .handle_mouse_with_clipboard(mouse, &mut self.clipboard);
            return;
        }

        if self.model_picker.is_visible() {
            self.model_picker.handle_mouse(mouse);
            return;
        }
        if self.reasoning_picker.is_visible() {
            self.reasoning_picker.handle_mouse(mouse);
            return;
        }
        if self.tier_picker.is_visible() {
            self.tier_picker.handle_mouse(mouse);
            return;
        }
        if self.sessions_picker.is_visible() {
            self.sessions_picker.handle_mouse(mouse);
            return;
        }

        if self.welcome_screen.is_visible() {
            if self.welcome_screen.handle_mouse(mouse) == Some(WelcomeAction::ConfigureProvider) {
                self.open_config_modal();
            }
            return;
        }

        // Handle mouse for question in input composer
        if self.input_composer.is_showing_question() && !self.command_palette.is_visible() {
            // Let the input composer handle the mouse (it will send the answer via its on_answer channel)
            self.input_composer.handle_mouse(mouse);
            return;
        }

        if self.approval_modal.is_visible() {
            let id = self.approval_modal.request().map(|r| r.id.clone());
            if let (Some(id), Some(decision)) = (id, self.approval_modal.handle_mouse(mouse)) {
                let _ = self
                    .approval_tx
                    .send(crate::events::Approval { id, decision })
                    .await;
            }
            return;
        }

        if self.command_palette.is_visible() {
            self.command_palette.handle_mouse(mouse);
            return;
        }
        if self.report_viewer.is_visible() {
            self.report_viewer.handle_mouse(mouse);
            return;
        }

        if mouse.kind == MouseEventKind::Down(crossterm::event::MouseButton::Left)
            && self.layout.sidebar_available
            && crate::ui::components::rect_contains(
                self.header.sidebar_chip(),
                mouse.column,
                mouse.row,
            )
        {
            self.toggle_sidebar();
            return;
        }

        if self.status_bar.handle_mcp_mouse(mouse) {
            return;
        }

        // A scrollbar or text-selection drag keeps the mouse until the button is released, wherever it goes.
        if self.conversation.captures_mouse()
            && matches!(mouse.kind, MouseEventKind::Drag(_) | MouseEventKind::Up(_))
        {
            if let ConversationMouse::Copy(text) = self.conversation.handle_mouse(mouse) {
                self.copy_to_clipboard(&text).await;
            }
            return;
        }

        // The composer sits over the bottom of the conversation, so it goes first.
        match self.input_composer.handle_mouse(mouse) {
            ComposerMouse::Ignored => {}
            ComposerMouse::Handled => return,
            ComposerMouse::Copy(text) => {
                self.copy_to_clipboard(&text).await;
                return;
            }
            ComposerMouse::Paste => {
                self.paste_from_clipboard();
                return;
            }
        }

        // Right-rail panels have their own non-overlapping regions.
        if self.todo_panel.handle_mouse(mouse) {
            return;
        }
        if self.fleet_view.handle_mouse(mouse) {
            if let Some(id) = self.fleet_view.take_report_request()
                && let Some(agent) = self.fleet_view.agent(&id)
            {
                self.report_viewer.show(agent.clone());
            }
            return;
        }
        if self.log_tail.handle_mouse(mouse) {
            return;
        }

        match self.conversation.handle_mouse(mouse) {
            ConversationMouse::Ignored => {}
            ConversationMouse::Handled => return,
            ConversationMouse::Copy(text) => {
                self.copy_to_clipboard(&text).await;
                return;
            }
        }

        // Wheel elsewhere (header, composer, status bar) still scrolls the conversation.
        match mouse.kind {
            MouseEventKind::ScrollUp => self.conversation.scroll_lines(-3),
            MouseEventKind::ScrollDown => self.conversation.scroll_lines(3),
            _ => {}
        }
    }

    /// Handle a key event.
    pub async fn handle_key(&mut self, key: KeyEvent) -> Result<bool> {
        if let Some(dialog) = &mut self.tab_dialog {
            dialog.handle_key(key);
            return Ok(true);
        }
        if !self.config_modal.is_visible() && !self.welcome_screen.is_visible() {
            let action = match (key.code, key.modifiers) {
                (KeyCode::Char('n'), KeyModifiers::CONTROL) => Some(TabAction::New),
                (KeyCode::Char('w'), KeyModifiers::CONTROL) => {
                    Some(TabAction::Close(self.selected_tab))
                }
                (KeyCode::Tab, KeyModifiers::CONTROL) => Some(TabAction::Next),
                (KeyCode::BackTab, modifiers) if modifiers.contains(KeyModifiers::CONTROL) => {
                    Some(TabAction::Previous)
                }
                (KeyCode::Tab, modifiers)
                    if modifiers == KeyModifiers::CONTROL | KeyModifiers::SHIFT =>
                {
                    Some(TabAction::Previous)
                }
                _ => None,
            };
            if let Some(action) = action {
                self.tab_action = Some(action);
                return Ok(true);
            }
        }
        // If config modal is visible, route keys to it first
        if self.config_modal.is_visible() {
            self.config_modal
                .handle_key_with_clipboard(key, &mut self.clipboard);
            return Ok(true);
        }

        if !self.welcome_screen.is_visible()
            && !self.report_viewer.is_visible()
            && clipboard::is_paste_key(key)
        {
            // Windows Terminal races the clipboard on Ctrl+V press (and also injects
            // text keystrokes). Act on key-*up* only: image paste after the lock is
            // free, and never arboard-paste text for Ctrl+V (that would duplicate the
            // terminal's injection). Shift+Insert still pastes text or image on release.
            #[cfg(windows)]
            let fire = key.kind == crossterm::event::KeyEventKind::Release;
            #[cfg(not(windows))]
            let fire = key.kind != crossterm::event::KeyEventKind::Release;
            if fire {
                if cfg!(windows) && clipboard::is_ctrl_v(key) {
                    if let Some(image) = self.clipboard_image_with_retry() {
                        self.handle_image_paste(image);
                    }
                } else {
                    self.paste_from_clipboard();
                }
            }
            return Ok(true);
        }

        if self.model_picker.is_visible() {
            self.model_picker.handle_key(key);
            return Ok(true);
        }
        if self.reasoning_picker.is_visible() {
            self.reasoning_picker.handle_key(key);
            return Ok(true);
        }
        if self.tier_picker.is_visible() {
            self.tier_picker.handle_key(key);
            return Ok(true);
        }
        if self.sessions_picker.is_visible() {
            self.sessions_picker.handle_key(key);
            return Ok(true);
        }

        if self.command_palette.is_selecting_permissions() {
            self.command_palette.handle_key(key);
            return Ok(true);
        }

        // Handle welcome screen (Esc dismiss, Enter configure provider; other keys ignored)
        if self.welcome_screen.is_visible() {
            if let Some(action) = self.welcome_screen.handle_key(key) {
                match action {
                    WelcomeAction::Dismiss => {
                        // Welcome dismissed, composer stays focused
                    }
                    WelcomeAction::ConfigureProvider => {
                        self.open_config_modal();
                    }
                }
            }
            return Ok(true);
        }

        // An open question in the input composer captures every key (Esc and Ctrl+C dismiss it, not the turn);
        // only the command palette, which sits above it, can still be opened.
        if self.input_composer.is_showing_question() && !self.command_palette.is_visible() {
            if key.code == KeyCode::Char('p') && key.modifiers == KeyModifiers::CONTROL {
                self.command_palette.show();
            } else {
                // Let the input composer handle the key (it will send the answer via its on_answer channel)
                self.input_composer.handle_key(key);
            }
            return Ok(true);
        }
        if self.report_viewer.is_visible()
            && !self.approval_modal.is_visible()
            && !self.command_palette.is_visible()
        {
            match key.code {
                KeyCode::Tab => {
                    self.fleet_view.select_next();
                    self.open_agent_report();
                }
                KeyCode::BackTab => {
                    self.fleet_view.select_prev();
                    self.open_agent_report();
                }
                _ => self.report_viewer.handle_key(key),
            }
            return Ok(true);
        }

        if !self.approval_modal.is_visible()
            && !self.command_palette.is_visible()
            && self.status_bar.handle_mcp_key(key)
        {
            return Ok(true);
        }

        // Global shortcuts
        match (key.code, key.modifiers) {
            (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                if self.turn_in_progress {
                    // Ctrl+C during turn: cancel the turn
                    self.input_composer.set_error("Cancelled".to_string());
                    // Send interrupt signal if we have a shutdown sender
                    if let Some(tx) = self.turn_shutdown_tx.take() {
                        let _ = tx.send(()).await;
                    }
                } else {
                    // Ctrl+C at idle: exit
                    self.running = false;
                }
                return Ok(true);
            }
            (KeyCode::Char('q'), KeyModifiers::CONTROL) => {
                self.running = false;
                return Ok(true);
            }
            (KeyCode::End, KeyModifiers::CONTROL) => {
                self.conversation.scroll_to_bottom();
                return Ok(true);
            }
            (KeyCode::Home, KeyModifiers::CONTROL) => {
                self.conversation.scroll_to_top();
                return Ok(true);
            }
            (KeyCode::Char('t'), KeyModifiers::CONTROL) => {
                self.toggle_theme();
                return Ok(true);
            }
            (KeyCode::BackTab, _)
                if !self.approval_modal.is_visible() && !self.command_palette.is_visible() =>
            {
                if let Some(handle) = &self.permission_mode {
                    self.apply_permission_mode(handle.get().next());
                }
                return Ok(true);
            }
            (KeyCode::Esc, KeyModifiers::NONE) if self.turn_in_progress => {
                // Esc during turn: interrupt model generation
                self.input_composer.set_error("Turn cancelled".to_string());
                if let Some(tx) = self.turn_shutdown_tx.take() {
                    let _ = tx.send(()).await;
                }
                return Ok(true);
            }
            (KeyCode::Esc, KeyModifiers::NONE) => {
                // Esc at idle: clear the prompts the cancelled turn left queued
                #[allow(clippy::collapsible_match)]
                if !self.command_palette.is_visible() && !self.approval_modal.is_visible() {
                    let dropped = self.clear_queue();
                    if dropped > 0 {
                        self.input_composer
                            .set_error(format!("Cleared {dropped} queued"));
                        return Ok(true);
                    }
                }
            }
            _ => {}
        }

        // An empty composer: `↑` takes the newest queued prompt back to edit it, and Enter
        // releases a queue held back by a cancelled or failed turn.
        if !self.approval_modal.is_visible()
            && !self.command_palette.is_visible()
            && self.input_composer.get_input().is_empty()
            && !self.queue.is_empty()
            && key.modifiers == KeyModifiers::NONE
        {
            match key.code {
                KeyCode::Up if self.recall_queued() => return Ok(true),
                KeyCode::Enter if self.queue.is_held() && !self.turn_in_progress => {
                    self.queue.release();
                    return Ok(true);
                }
                _ => {}
            }
        }

        // If modal is visible, handle modal keys first
        if self.approval_modal.is_visible() {
            let id = self.approval_modal.request().map(|r| r.id.clone());
            if let (Some(id), Some(decision)) = (id, self.approval_modal.handle_key(key)) {
                let _ = self
                    .approval_tx
                    .send(crate::events::Approval { id, decision })
                    .await;
            }
            return Ok(true);
        }

        // If command palette is visible, handle palette keys
        if self.command_palette.is_visible() {
            self.command_palette.handle_key(key);
            return Ok(true);
        }

        // Handle command palette trigger: Ctrl+P anywhere, `:` only on an empty composer
        // so colons can be typed in prompts.
        let ctrl_p = key.code == KeyCode::Char('p') && key.modifiers == KeyModifiers::CONTROL;
        let colon = key.code == KeyCode::Char(':')
            && key.modifiers == KeyModifiers::NONE
            && self.input_composer.get_input().is_empty();
        if ctrl_p || colon {
            self.command_palette.show();
            return Ok(true);
        }

        // Let input composer handle keys if not in a turn
        if self.input_composer.handle_key(key) {
            return Ok(true);
        }

        // Handle other keys based on focus (conversation scroll, etc.)
        match key.code {
            KeyCode::Up => {
                self.conversation.scroll_up();
            }
            KeyCode::Down => {
                self.conversation.scroll_down();
            }
            KeyCode::PageUp => {
                self.conversation
                    .scroll_page_up(self.layout.conversation.height as usize);
            }
            KeyCode::PageDown => {
                self.conversation
                    .scroll_page_down(self.layout.conversation.height as usize);
            }
            KeyCode::Home => {
                self.conversation.scroll_to_top();
            }
            KeyCode::End => {
                self.conversation.scroll_to_bottom();
            }
            KeyCode::Tab => {
                // Cycle focus between panels (simplified)
            }
            KeyCode::Char('f') => {
                self.log_tail.cycle_filter();
            }
            KeyCode::Char(' ') => {
                // Toggle todo at selection
                if let Some(idx) = self.todo_panel.selected() {
                    self.todo_panel.toggle(idx);
                }
            }
            KeyCode::Enter => {
                // Expand/collapse the selected message's tool calls (and their diffs)
                self.conversation.toggle_selected();
            }
            _ => {}
        }

        Ok(true)
    }

    fn open_agent_report(&mut self) {
        if self.fleet_view.selected_subagent().is_none() {
            self.fleet_view.select_next();
        }
        if let Some(id) = self.fleet_view.selected_subagent()
            && let Some(agent) = self.fleet_view.agent(&id)
        {
            self.report_viewer.show(agent.clone());
        } else {
            self.input_composer
                .set_error("No agents in this session".into());
        }
    }

    /// Handle a command palette action.
    async fn handle_command_action(&mut self, action: CommandAction) {
        match action {
            CommandAction::Tabs => self.tab_action = Some(TabAction::List),
            CommandAction::Agents
                if self.approval_modal.is_visible() || self.input_composer.is_showing_question() => {}
            CommandAction::Agents => self.open_agent_report(),
            CommandAction::Help => {
                self.emit_log(
                    crate::events::LogLevel::Info,
                    "Help: Ctrl+P opens the command palette; type a command (/undo, /redo, /todos, /agents, /logs, /compact, /context, /sidebar, /mcp, /rotate, /provider, /model, /thinking, /sessions, /permissions) in the prompt to run it"
                        .to_string(),
                )
                .await;
            }
            CommandAction::Undo | CommandAction::Redo | CommandAction::Compact
                if self.turn_in_progress =>
            {
                let command = action.command().to_string();
                self.refuse_during_turn(&command).await;
            }
            CommandAction::Undo => {
                let _ = self.undo_redo_tx.try_send(UndoRedoAction::Undo);
                self.emit_log(crate::events::LogLevel::Info, "Undo requested".to_string())
                    .await;
            }
            CommandAction::Redo => {
                let _ = self.undo_redo_tx.try_send(UndoRedoAction::Redo);
                self.emit_log(crate::events::LogLevel::Info, "Redo requested".to_string())
                    .await;
            }
            CommandAction::Permissions
            | CommandAction::SetPermissionMode(_)
            | CommandAction::Sidebar
                if self.approval_modal.is_visible() => {}
            CommandAction::Permissions => {
                if let Some(handle) = &self.permission_mode {
                    self.command_palette.show_permissions(handle.get());
                } else {
                    self.input_composer
                        .set_error("Permission mode is not available".into());
                }
            }
            CommandAction::SetPermissionMode(mode) => {
                self.apply_permission_mode(mode);
            }
            CommandAction::Sidebar => self.toggle_sidebar(),
            CommandAction::Todos => {
                self.todo_panel.toggle_expanded();
            }
            CommandAction::Logs => {
                self.log_tail.cycle_filter();
            }
            CommandAction::Compact => {
                let _ = self.compaction_tx.try_send(CompactionAction::Compact);
                self.emit_log(
                    crate::events::LogLevel::Info,
                    "Manual compaction requested".to_string(),
                )
                .await;
            }
            CommandAction::Context => {
                let report = self
                    .context_snapshot
                    .as_ref()
                    .map(|snapshot| snapshot.read().unwrap_or_else(|e| e.into_inner()).clone());
                match report {
                    Some(report) => {
                        self.status_bar.show_context(Some(report));
                    }
                    None => {
                        self.emit_log(
                            crate::events::LogLevel::Error,
                            "Context estimate is not available".to_string(),
                        )
                        .await;
                    }
                }
            }
            CommandAction::Rotate => {
                if let Some(session_manager) = &self.session_manager {
                    let session_manager = session_manager.clone();
                    tokio::spawn(async move {
                        let mut sm = session_manager.lock().await;
                        if let Err(e) = sm.rotate() {
                            eprintln!("Failed to rotate session: {}", e);
                        } else {
                            eprintln!("Session log rotated to new segment");
                        }
                    });
                }
            }
            CommandAction::Provider => self.open_config_modal(),
            CommandAction::Model => self.open_model_picker().await,
            CommandAction::Thinking => self.open_reasoning_picker().await,
            CommandAction::Tier => self.open_tier_picker().await,
            CommandAction::Sessions => self.open_sessions_picker().await,
            CommandAction::Mcp => self.status_bar.show_mcp(),
        }
    }

    /// Handle terminal resize.
    pub fn handle_resize(&mut self, width: u16, height: u16) -> Result<()> {
        self.resize_view(width, height);
        let area = ratatui::layout::Rect::new(0, 0, width, height);
        self.terminal.resize(area)?;
        Ok(())
    }

    fn resize_view(&mut self, width: u16, height: u16) {
        self.width = width;
        self.height = height;

        let area = ratatui::layout::Rect::new(0, 0, width, height);
        let theme = self.theme_manager.current();
        self.layout = LayoutRects::with_sidebar(area, &theme, self.sidebar_open);
        if !self.layout.sidebar_available {
            self.sidebar_open = false;
        }

        // Update component widths
        self.status_bar.set_width(width);
        self.input_composer.set_max_width(width);
    }

    /// Toggle theme.
    fn toggle_theme(&mut self) {
        if let Ok(_new_variant) = self.theme_manager.toggle() {
            let theme = self.theme_manager.current();
            self.header.set_theme(theme.clone());
            self.conversation.set_theme(theme.clone());
            self.todo_panel.set_theme(theme.clone());
            self.fleet_view.set_theme(theme.clone());
            self.report_viewer.set_theme(theme.clone());
            self.config_modal.set_theme(theme.clone());
            self.status_bar.set_theme(theme.clone());
            self.log_tail.set_theme(theme.clone());
            self.approval_modal.set_theme(theme.clone());
            self.command_palette.set_theme(theme.clone());
            self.model_picker.set_theme(theme.clone());
            self.reasoning_picker.set_theme(theme.clone());
            self.tier_picker.set_theme(theme.clone());
            self.sessions_picker.set_theme(theme.clone());
            self.input_composer.set_theme(theme.clone());
            self.welcome_screen.set_theme(theme.clone());
            self.layout = LayoutRects::with_sidebar(
                ratatui::layout::Rect::new(0, 0, self.width, self.height),
                &theme,
                self.sidebar_open,
            );
        }
    }

    /// Handle events from the event channel.
    async fn handle_events(&mut self) {
        while let Ok(event) = self.event_rx.try_recv() {
            // Update components
            self.conversation.handle_event(&event);
            self.todo_panel.handle_event(&event);
            self.fleet_view.handle_event(&event);
            self.report_viewer.handle_event(&event, &self.fleet_view);
            self.log_tail.handle_event(&event);
            self.input_composer.handle_event(&event);

            // Update status bar
            if let Event::Status(status) = &event {
                self.status_bar.update(status.clone());
                self.current_reasoning = status.reasoning.clone();
                // Track provider_configured from status events
                if self.model_sources.is_some() {
                    self.refresh_model_sources();
                } else {
                    self.provider_configured = status.provider_configured;
                }
            }

            // Show approval modal
            if let Event::ApprovalRequest(req) = &event {
                self.report_viewer.hide();
                if self.command_palette.is_visible() {
                    self.command_palette.hide();
                }
                self.approval_modal.show(req.clone());
            }

            // Questions open in the input composer; an answer (or the end of the turn or of the asking
            // sub-agent) closes it, wherever it came from.
            match &event {
                Event::Question(q) => {
                    self.report_viewer.hide();
                    self.input_composer.show_question(q.clone());
                }
                Event::Answer(a) => {
                    if self.input_composer.current_question_id() == Some(&a.id) {
                        self.input_composer.hide_question();
                    }
                }
                Event::Interrupted(_) | Event::Error(_) => {
                    self.input_composer.hide_question();
                }
                Event::SubAgentComplete(c) => {
                    // Check if the current question belongs to this sub-agent
                    if let Some(id) = self.input_composer.current_question_id() {
                        if id.starts_with(&format!("{}/", c.subagent_id)) {
                            self.input_composer.hide_question();
                        }
                    }
                }
                Event::SubAgentError(e) => {
                    if let Some(id) = self.input_composer.current_question_id() {
                        if id.starts_with(&format!("{}/", e.subagent_id)) {
                            self.input_composer.hide_question();
                        }
                    }
                }
                _ => {}
            }

            // Handle config saved: update UI state
            if let Event::ConfigSaved(saved) = &event {
                self.on_config_saved(saved);
            }

            // Handle typing indicator for streaming
            if let Event::Token(_) = &event {
                self.conversation.set_typing_indicator(false);
            }
        }

        // Check for config modal results (saved/cancelled)
        self.check_config_modal_result();
    }

    /// Render the UI (public for external loop integration).
    #[allow(clippy::too_many_arguments)]
    pub fn render_ui(
        frame: &mut ratatui::Frame,
        layout: &LayoutRects,
        header: &mut components::Header,
        conversation: &mut ConversationPane,
        todo_panel: &mut TodoPanel,
        fleet_view: &mut FleetView,
        status_bar: &mut StatusBar,
        log_tail: &mut LogTailPanel,
        approval_modal: &ApprovalModal,
        command_palette: &CommandPalette,
        input_composer: &mut InputComposer,
        welcome_screen: &WelcomeScreen,
        config_modal: &ConfigModal,
        model_picker: &ModelPicker,
        reasoning_picker: &ReasoningPicker,
        tier_picker: &TierPicker,
        sessions_picker: &SessionsPicker,
        report_viewer: &mut AgentReportViewer,
        theme: &Theme,
        tabs: Option<(&[String], usize)>,
    ) {
        let area = frame.area();

        // Panels re-register their mouse regions when drawn; drop last frame's.
        conversation.clear_hits();
        todo_panel.clear_hits();
        fleet_view.clear_hits();
        log_tail.clear_hits();

        // The composer wraps its text to the screen width and grows with it.
        input_composer.set_max_width(layout.status_bar.width);

        // Always render main layout regions (input composer always visible)
        let sidebar = layout.sidebar_available.then_some(layout.has_right_rail());
        header.render(layout.header, frame.buffer_mut(), sidebar);
        let composer_height = layout.composer_height(input_composer.required_height());
        conversation.render(
            LayoutRects::above_composer(layout.conversation, composer_height),
            frame.buffer_mut(),
        );
        if let Some(right_rail) = layout.right_rail {
            Self::render_right_rail(
                frame,
                LayoutRects::above_composer(right_rail, composer_height),
                todo_panel,
                fleet_view,
                log_tail,
                theme,
            );
        }
        input_composer.render(layout.composer_area(composer_height), frame.buffer_mut());
        status_bar.render(layout.status_bar, frame.buffer_mut());
        if let Some((labels, selected)) = tabs {
            tabs::render_strip(
                labels,
                selected,
                ratatui::layout::Rect::new(
                    area.x,
                    area.y.saturating_add(1),
                    area.width,
                    area.height.saturating_sub(1).min(1),
                ),
                frame.buffer_mut(),
                theme,
            );
        }

        let overlay_open = status_bar.is_popup_open()
            || welcome_screen.is_visible()
            || config_modal.is_visible()
            || model_picker.is_visible()
            || reasoning_picker.is_visible()
            || tier_picker.is_visible()
            || sessions_picker.is_visible()
            || report_viewer.is_visible()
            || approval_modal.is_visible()
            || command_palette.is_visible();
        if overlay_open {
            components::overlay::dim_backdrop(frame.buffer_mut(), area, theme);
        }

        status_bar.render_mcp_popup(area, frame.buffer_mut());
        status_bar.render_context_popup(area, frame.buffer_mut());
        report_viewer.render(area, frame.buffer_mut());

        // Render modal overlays on top
        if welcome_screen.is_visible() {
            welcome_screen.render(area, frame.buffer_mut());
        }

        if config_modal.is_visible() {
            config_modal.render(area, frame.buffer_mut());
        }

        if model_picker.is_visible() {
            model_picker.render(area, frame.buffer_mut());
        }
        if reasoning_picker.is_visible() {
            reasoning_picker.render(area, frame.buffer_mut());
        }
        if tier_picker.is_visible() {
            tier_picker.render(area, frame.buffer_mut());
        }
        if sessions_picker.is_visible() {
            sessions_picker.render(area, frame.buffer_mut());
        }

        // Render approval modal overlay
        if approval_modal.is_visible() {
            approval_modal.render(area, frame.buffer_mut());
        }

        // Render command palette overlay
        if command_palette.is_visible() {
            command_palette.render(area, frame.buffer_mut());
        }
    }

    /// Render the right rail: a faint divider, then the todo, agents and log sections.
    fn render_right_rail(
        frame: &mut ratatui::Frame,
        area: ratatui::layout::Rect,
        todo_panel: &mut TodoPanel,
        fleet_view: &mut FleetView,
        log_tail: &mut LogTailPanel,
        theme: &Theme,
    ) {
        let buf = frame.buffer_mut();
        buf.set_style(area, theme.style(crate::ui::theme::SemanticRole::CanvasBg));
        let faint = theme.style(crate::ui::theme::SemanticRole::Faint);
        for y in area.top()..area.bottom() {
            buf.set_string(area.x, y, "│", faint);
        }
        let area = ratatui::layout::Rect {
            x: area.x + 1,
            width: area.width.saturating_sub(1),
            ..area
        };
        // A tall rail gives the logs the most room; a short one splits it evenly.
        use ratatui::layout::Constraint::{Length, Min, Percentage};
        let constraints = if area.height >= 20 {
            [Percentage(30), Percentage(20), Min(4)]
        } else {
            let each = (area.height / 3).max(5);
            [Length(each), Length(each), Min(3)]
        };
        let layout = ratatui::layout::Layout::default()
            .direction(ratatui::layout::Direction::Vertical)
            .constraints(constraints)
            .split(area);

        todo_panel.render(layout[0], frame.buffer_mut());
        fleet_view.render(layout[1], frame.buffer_mut());
        log_tail.render(layout[2], frame.buffer_mut());
    }

    /// Suspend the TUI (for running external commands).
    pub fn suspend(&mut self) -> Result<()> {
        self.cleanup()?;
        self.suspended = true;
        Ok(())
    }

    /// Resume the TUI after suspension.
    pub fn resume(&mut self) -> Result<()> {
        crossterm::terminal::enable_raw_mode()?;
        crossterm::execute!(io::stdout(), crossterm::terminal::EnterAlternateScreen)?;
        crossterm::execute!(io::stdout(), crossterm::event::EnableMouseCapture)?;
        set_bracketed_paste(true);
        self.suspended = false;
        Ok(())
    }
}

/// Ask the terminal to deliver a paste as one `Event::Paste` instead of keystrokes, so
/// newlines in pasted text don't submit the prompt. Skipped on Windows: the console API
/// would deliver the bracket markers as key presses. There the composer detects pastes by
/// key timing instead. Failure is harmless (the terminal just sends keystrokes).
fn set_bracketed_paste(enable: bool) {
    #[cfg(not(windows))]
    {
        let _ = if enable {
            crossterm::execute!(io::stdout(), crossterm::event::EnableBracketedPaste)
        } else {
            crossterm::execute!(io::stdout(), crossterm::event::DisableBracketedPaste)
        };
    }
    #[cfg(windows)]
    let _ = enable;
}

fn exchange_and_resize<B: ratatui::backend::Backend>(
    next: &mut Terminal<B>,
    active: &mut Terminal<B>,
    next_owned: &mut bool,
    active_owned: &mut bool,
    area: ratatui::layout::Rect,
) -> std::result::Result<(), B::Error> {
    std::mem::swap(next, active);
    std::mem::swap(next_owned, active_owned);
    if *next_owned {
        next.resize(area)?;
    }
    Ok(())
}

impl Drop for TerminalApp {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
}

/// Get current Unix timestamp in milliseconds.
pub fn current_timestamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{Message, MessageRole};
    use crate::ui::theme::ThemeVariant;

    async fn agent_report_app() -> TerminalApp {
        let mut app = TerminalApp::new_session(
            ThemeVariant::Dark,
            None,
            false,
            #[cfg(feature = "markdown")]
            crate::ui::components::RenderMode::Plain,
        )
        .unwrap();
        app.welcome_screen.hide();
        app.fleet_view
            .add_subagent("child".into(), "explore".into(), 1);
        app.event_tx
            .send(Event::SubAgentComplete(crate::events::SubAgentComplete {
                subagent_id: "child".into(),
                todo_id: "todo".into(),
                summary: "Completed".into(),
                tokens_used: 100,
                result: crate::events::ToolResult {
                    id: "report".into(),
                    name: "subagent".into(),
                    args: serde_json::json!({}),
                    output: "# Report\n\nFull report contents.".into(),
                    ok: true,
                    duration_ms: 1,
                    truncated: false,
                    exit_code: Some(0),
                    timed_out: false,
                    cancelled: false,
                    images: Vec::new(),
                },
                ts: 1,
            }))
            .unwrap();
        app.process_pending().await;
        let panel = ratatui::layout::Rect::new(50, 5, 28, 6);
        app.fleet_view
            .render(panel, &mut ratatui::buffer::Buffer::empty(panel));
        app.handle_mouse(components::test_util::click(52, 6)).await;
        assert!(app.report_viewer.is_visible());
        app
    }

    #[tokio::test]
    async fn agent_report_input_never_changes_the_composer_or_cancels_a_turn() {
        let mut app = agent_report_app().await;
        let area = ratatui::layout::Rect::new(0, 0, 80, 24);
        let mut buffer = ratatui::buffer::Buffer::empty(area);
        app.report_viewer.render(area, &mut buffer);
        let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
        assert!(
            text.contains("# Report"),
            "the viewer inherits plain-text mode"
        );
        app.input_composer.paste("draft");
        app.turn_in_progress = true;
        let (shutdown_tx, mut shutdown_rx) = mpsc::channel(1);
        app.turn_shutdown_tx = Some(shutdown_tx);
        let before = app.conversation.len();
        for code in [KeyCode::Char('x'), KeyCode::Enter, KeyCode::PageDown] {
            app.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
                .await
                .unwrap();
        }
        app.handle_paste("not a prompt");
        app.handle_paste("");
        app.handle_image_paste(crate::model::ImagePart {
            media_type: "image/png".into(),
            data: "AA==".into(),
        });
        assert_eq!(app.input_composer.get_input(), "draft");
        assert_eq!(app.conversation.len(), before);
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .await
            .unwrap();
        assert!(!app.report_viewer.is_visible());
        assert!(app.turn_in_progress && app.turn_shutdown_tx.is_some());
        assert!(matches!(
            shutdown_rx.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        app.handle_mouse(components::test_util::click(52, 6)).await;
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL))
            .await
            .unwrap();
        assert!(!app.report_viewer.is_visible());
        assert!(matches!(
            shutdown_rx.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        app.handle_mouse(components::test_util::click(52, 6)).await;
        app.tab_labels = vec!["first".into(), "second".into()];
        app.handle_mouse(components::test_util::click(0, 1)).await;
        assert!(!app.report_viewer.is_visible());
        assert!(
            app.tab_action.is_none(),
            "outside clicks must not pass through"
        );
    }

    #[tokio::test]
    async fn agent_report_yields_to_questions_and_approvals() {
        for event in [
            Event::Question(crate::events::Question {
                id: "child/question".into(),
                question: "Which port?".into(),
                options: Vec::new(),
                allow_free_text: true,
            }),
            Event::ApprovalRequest(crate::events::ApprovalRequest {
                id: "child/approval".into(),
                tool: "run".into(),
                args: serde_json::json!({}),
                diff: None,
            }),
        ] {
            let question = matches!(event, Event::Question(_));
            let mut app = agent_report_app().await;
            app.event_tx.send(event).unwrap();
            app.process_pending().await;
            assert!(!app.report_viewer.is_visible());
            assert_eq!(app.input_composer.is_showing_question(), question);
            assert_eq!(app.approval_modal.is_visible(), !question);
        }
    }

    #[tokio::test]
    async fn agent_report_keyboard_access_cycles_agents_without_sending_a_prompt() {
        let mut app = agent_report_app().await;
        app.report_viewer.hide();
        app.fleet_view
            .add_subagent("second".into(), "plan".into(), 1);
        app.input_composer.set_input("/agents");
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .unwrap();
        app.process_pending().await;
        assert!(app.report_viewer.is_visible());
        assert!(app.input_composer.get_input().is_empty());
        assert_eq!(app.fleet_view.selected_subagent().as_deref(), Some("child"));
        let before = app.conversation.len();
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))
            .await
            .unwrap();
        assert_eq!(
            app.fleet_view.selected_subagent().as_deref(),
            Some("second")
        );
        app.handle_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT))
            .await
            .unwrap();
        assert_eq!(app.fleet_view.selected_subagent().as_deref(), Some("child"));
        assert_eq!(app.conversation.len(), before);
        app.show_restored_session(&[], Vec::new());
        assert!(!app.report_viewer.is_visible());
    }

    #[tokio::test]
    async fn additional_tabs_inherit_provider_management_and_removal_refreshes_sources() {
        use crate::ui::components::config_modal::ConfigStep;
        let mut first = TerminalApp::new_session(
            ThemeVariant::Dark,
            None,
            false,
            #[cfg(feature = "markdown")]
            crate::ui::components::RenderMode::Auto,
        )
        .unwrap();
        first.set_providers_loader(Arc::new(|| {
            vec![ConfiguredProviderInfo {
                name: "gateway".into(),
                kind: "openai-compatible".into(),
                base_url: "https://example.invalid".into(),
                has_api_key: true,
                label: None,
            }]
        }));
        first.set_model_sources(Arc::new(Vec::new));
        let mut second = TerminalApp::new_session(
            ThemeVariant::Dark,
            None,
            false,
            #[cfg(feature = "markdown")]
            crate::ui::components::RenderMode::Auto,
        )
        .unwrap();
        second.inherit_session_preferences(&first);
        second.open_config_modal();
        second
            .handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE))
            .await
            .unwrap();
        assert_eq!(second.config_modal.step(), ConfigStep::ConfiguredProviders);
        second.provider_configured = true;
        second
            .config_modal_tx
            .try_send(ConfigModalResult::ProviderRemoved {
                path: "config.toml".into(),
                name: "gateway".into(),
            })
            .unwrap();
        second.process_pending().await;
        assert_eq!(second.take_removed_providers(), ["gateway"]);
        assert!(!second.provider_configured);
    }

    #[tokio::test]
    async fn setup_result_uses_qualified_selection_and_cached_display_name_immediately() {
        use crate::config::{Config, ProviderSection};
        use crate::model::list::{ListedModel, listing_cache_file_path, write_cached_listing};
        use crate::ui::components::config_modal::{ConfigFormData, ProviderKind};
        use ratatui::{buffer::Buffer, layout::Rect};

        let url = format!("https://setup-status-{}.example/v1", uuid::Uuid::new_v4());
        write_cached_listing(
            &url,
            &[ListedModel {
                id: "vendor/fixture:free".into(),
                name: Some("Vendor: Fixture (free)".into()),
                ..Default::default()
            }],
        )
        .unwrap();
        let config = Config {
            providers: std::collections::HashMap::from([(
                "OpenRouter".into(),
                ProviderSection {
                    base_url: Some(url.clone()),
                    api_key: Some("test-key".into()),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        };
        let mut app = TerminalApp::new_session(
            ThemeVariant::Dark,
            None,
            false,
            #[cfg(feature = "markdown")]
            crate::ui::components::RenderMode::Auto,
        )
        .unwrap();
        app.set_model_sources(Arc::new(move || ModelSource::from_config(&config)));
        app.status_bar.update(crate::events::Status {
            model: "unavailable-model".into(),
            tier: None,
            tier_source: None,
            reasoning: None,
            provider_configured: false,
            tokens_in: 0,
            cache_read_tokens: 0,
            tokens_out: 0,
            context: None,
            cost_usd: 0.0,
            elapsed_ms: 0,
            retries: 0,
            mode: "interactive".into(),
            mcp: None,
        });
        app.config_modal_tx
            .try_send(ConfigModalResult::Saved {
                path: std::path::PathBuf::from("config.toml"),
                data: ConfigFormData {
                    provider_kind: Some(ProviderKind::OpenRouter),
                    provider_label: "OpenRouter".into(),
                    model: "vendor/fixture:free".into(),
                    base_url: url.clone(),
                    ..Default::default()
                },
            })
            .unwrap();
        app.process_pending().await;
        app.process_pending().await;
        assert_eq!(app.get_current_model(), "OpenRouter/vendor/fixture:free");
        assert!(app.take_provider_reload());
        assert!(app.provider_configured);
        assert!(!app.model_picker.is_visible());
        for (width, height) in [(80, 24), (120, 40)] {
            let area = Rect::new(0, height - 1, width, 1);
            let mut buffer = Buffer::empty(area);
            app.status_bar.render(area, &mut buffer);
            let text: String = buffer.content().iter().map(|cell| cell.symbol()).collect();
            assert!(text.starts_with(" Vendor: Fixture (free) "), "{text}");
        }
        std::fs::remove_file(listing_cache_file_path(&url).unwrap()).unwrap();
    }

    #[test]
    fn terminal_ownership_follows_focused_session() {
        use ratatui::{backend::TestBackend, layout::Rect};

        let mut active = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut parked = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut active_owned = true;
        let mut parked_owned = false;
        exchange_and_resize(
            &mut parked,
            &mut active,
            &mut parked_owned,
            &mut active_owned,
            Rect::new(0, 0, 80, 24),
        )
        .unwrap();
        assert!(parked_owned);
        assert!(!active_owned);
    }

    #[test]
    fn exchanging_unowned_views_does_not_clear_a_terminal() {
        use ratatui::{backend::TestBackend, layout::Rect, widgets::Paragraph};

        let area = Rect::new(0, 0, 80, 24);
        let mut active = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut parked = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut active_owned = false;
        let mut parked_owned = false;
        active
            .draw(|frame| frame.render_widget(Paragraph::new("keep"), area))
            .unwrap();
        exchange_and_resize(
            &mut parked,
            &mut active,
            &mut parked_owned,
            &mut active_owned,
            area,
        )
        .unwrap();
        assert_eq!(parked.backend().buffer()[(0, 0)].symbol(), "k");
    }

    #[test]
    fn tab_handoff_repaints_unchanged_cells_after_screen_clear() {
        use ratatui::{
            backend::{Backend, TestBackend},
            layout::Rect,
            widgets::Paragraph,
        };
        for (width, height) in [(80, 24), (120, 40)] {
            let area = Rect::new(0, 0, width, height);
            let mut active = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut parked = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut active_owned = true;
            let mut parked_owned = false;
            active
                .draw(|frame| frame.render_widget(Paragraph::new("Shared text in tab one"), area))
                .unwrap();

            active.backend_mut().clear().unwrap();
            exchange_and_resize(
                &mut parked,
                &mut active,
                &mut parked_owned,
                &mut active_owned,
                area,
            )
            .unwrap();
            parked
                .draw(|frame| frame.render_widget(Paragraph::new("Shared text in tab two"), area))
                .unwrap();
            let row = (0..width)
                .map(|x| parked.backend().buffer()[(x, 0)].symbol())
                .collect::<String>();
            assert!(row.starts_with("Shared text in tab two"), "{row}");

            parked.backend_mut().clear().unwrap();
            exchange_and_resize(
                &mut active,
                &mut parked,
                &mut active_owned,
                &mut parked_owned,
                area,
            )
            .unwrap();
            active
                .draw(|frame| frame.render_widget(Paragraph::new("Shared text in tab one"), area))
                .unwrap();
            let row = (0..width)
                .map(|x| active.backend().buffer()[(x, 0)].symbol())
                .collect::<String>();
            assert!(row.starts_with("Shared text in tab one"), "{row}");
        }
    }

    #[tokio::test]
    async fn tab_shortcuts_work_while_an_approval_is_open() {
        let mut app = TerminalApp::new_session(
            ThemeVariant::Dark,
            None,
            false,
            #[cfg(feature = "markdown")]
            crate::ui::components::RenderMode::Auto,
        )
        .unwrap();
        app.welcome_screen.hide();
        app.approval_modal.show(crate::events::ApprovalRequest {
            id: "approval".into(),
            tool: "write".into(),
            args: serde_json::json!({}),
            diff: None,
        });
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::CONTROL))
            .await
            .unwrap();
        assert!(matches!(app.tab_action.take(), Some(TabAction::Next)));
        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL))
            .await
            .unwrap();
        assert!(matches!(app.tab_action, Some(TabAction::New)));
    }

    #[test]
    fn responsive_frames_keep_conversation_composer_and_rail_disjoint_on_resize() {
        use ratatui::{Terminal, backend::TestBackend, layout::Rect};
        let theme = Theme::default_dark();
        let mut conversation = ConversationPane::new(theme.clone());
        conversation.set_reduced_motion(true);
        conversation.handle_event(&Event::Message(Message {
            role: MessageRole::Assistant,
            content: (0..60).map(|i| format!("answer row {i}\n")).collect(),
            thinking: None,
            tool_calls: None,
            tool_call_id: None,
            ts: 0,
            extras: Default::default(),
        }));
        let mut todos = TodoPanel::new(theme.clone());
        let mut fleet = FleetView::new(theme.clone());
        let mut logs = LogTailPanel::new(theme.clone());
        let mut status = StatusBar::new(theme.clone());
        let mut composer = InputComposer::new(theme.clone());
        let mut welcome = WelcomeScreen::new(theme.clone(), "test".into());
        welcome.hide();
        let mut header = components::Header::new(theme.clone());
        for (width, height, has_rail) in [
            (120, 40, true),
            (80, 24, false),
            (90, 40, false),
            (100, 30, true),
            (140, 24, false),
            (120, 40, true),
        ] {
            let area = Rect::new(0, 0, width, height);
            let layout = LayoutRects::with_sidebar(area, &theme, has_rail);
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| {
                    TerminalApp::render_ui(
                        frame,
                        &layout,
                        &mut header,
                        &mut conversation,
                        &mut todos,
                        &mut fleet,
                        &mut status,
                        &mut logs,
                        &ApprovalModal::new(theme.clone()),
                        &CommandPalette::new(theme.clone(), true),
                        &mut composer,
                        &welcome,
                        &ConfigModal::new(theme.clone()),
                        &ModelPicker::new(theme.clone()),
                        &ReasoningPicker::new(theme.clone()),
                        &TierPicker::new(theme.clone()),
                        &SessionsPicker::new(theme.clone()),
                        &mut AgentReportViewer::new(theme.clone()),
                        &theme,
                        None,
                    );
                })
                .unwrap();
            let buf = terminal.backend().buffer();
            let row_text = |y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>();
            let text = (0..height).map(row_text).collect::<Vec<_>>().join("\n");
            assert_eq!(
                text.contains("Agents"),
                has_rail,
                "{width}x{height}\n{text}"
            );
            assert_eq!(text.contains("Todos"), has_rail, "{text}");
            assert_eq!(text.contains("Logs"), has_rail, "{text}");
            if layout.sidebar_available {
                let expected = if has_rail {
                    "≡ sidebar ✓"
                } else {
                    "≡ sidebar"
                };
                assert!(row_text(0).contains(expected), "{width}x{height}\n{text}");
                let chip = header.sidebar_chip();
                assert!(chip.width > 0 && chip.right() <= width);
            } else {
                assert!(!row_text(0).contains("sidebar"), "{text}");
            }
            assert!(!text.contains("Conversation"), "{text}");
            let composer_y = height - 1 - composer.required_height();
            assert_eq!(buf[(0, composer_y)].symbol(), "╭", "{text}");
            assert_eq!(buf[(width - 1, height - 2)].symbol(), "╯", "{text}");
            assert!(row_text(composer_y + 1).contains("› "), "{text}");
            if let Some(rail) = layout.right_rail {
                assert_eq!(rail.x, layout.conversation.right());
                assert!(rail.width <= 36);
                for y in layout.conversation.y..composer_y {
                    let rail_text: String = (rail.x..rail.right())
                        .map(|x| buf[(x, y)].symbol())
                        .collect();
                    assert!(!rail_text.contains("answer row"), "{text}");
                }
            } else {
                assert!(!todos.handle_mouse(crate::ui::components::test_util::click(10, 10)));
                assert!(!fleet.handle_mouse(crate::ui::components::test_util::click(10, 10)));
                assert!(!logs.handle_mouse(crate::ui::components::test_util::click(10, 10)));
            }
        }
    }

    #[test]
    fn test_theme_variant() {
        assert_eq!(ThemeVariant::default(), ThemeVariant::Dark);
        assert_eq!("light".parse::<ThemeVariant>(), Ok(ThemeVariant::Light));
        assert_eq!("dark".parse::<ThemeVariant>(), Ok(ThemeVariant::Dark));
    }
}
