//! Conversation pane component — vertical message list with streaming token render.
//!
//! Per tui-design.md §5.1, §5.2:
//! - User messages left-aligned with `user` chip
//! - Assistant messages with `assistant` chip and streaming token render
//! - Tool results indented under assistant turn, collapsed by default
//! - Newest message at bottom; autoscroll follows stream unless user scrolls up
//! - Typewriter cursor blink; typing indicator (three pulsing dots) while model thinking

use super::ListHits;
use super::diff_view;
use crate::events::{
    Answer, AnswerStatus, CompactionEvent, CompactionStrategy, ContextWarning, ContextWarningLevel,
    Event, FileDiff, Message, MessageRole, ModelCall, SubAgentError, ToolCall, ToolCallStatus,
    ToolResult,
};
#[cfg(feature = "markdown")]
use crate::ui::components::markdown::{RenderMode, render_markdown};
use crate::ui::theme::{SemanticRole, Theme};
use ratatui::{
    buffer::Buffer,
    layout::Rect as RRect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, ListState, Scrollbar, ScrollbarOrientation},
};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Maximum number of messages to keep in memory (prevent unbounded growth).
const MAX_MESSAGES: usize = 1000;

/// Maximum lines per message before truncation indicator.
const MAX_MESSAGE_LINES: usize = 200;

/// Diff rows shown for an expanded edit before the "… N more" row.
const DIFF_ROWS: usize = 40;

/// Diff rows start under the call's name, like its arguments do.
const DIFF_INDENT: &str = "  │   ";

/// Diffs received before their tool call row; older ones are dropped.
const MAX_PENDING_DIFFS: usize = 32;

/// Rows of an expanded thinking block; a longer one keeps its newest rows.
const THINKING_ROWS: usize = 40;

/// Thinking rows start under the chip, like tool call rows do.
const THINKING_INDENT: &str = "  │ ";

/// Characters of a retry's reason shown in its notice; the Logs panel keeps the full text.
const RETRY_REASON_CHARS: usize = 160;

/// Characters of a question or answer shown in its `asked:` row.
const ASKED_CHARS: usize = 200;

/// Questions held open at once before the oldest bookkeeping is dropped.
const MAX_OPEN_QUESTIONS: usize = 32;

/// What a notice reports; sets its glyph and color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoticeKind {
    Error,
    ContextWarning,
    Retry,
    Cancelled,
    Compaction,
    SubAgentDone,
    SubAgentStopped,
    SubAgentFailed,
    /// A question the model asked and how it was resolved.
    Asked,
}

impl NoticeKind {
    /// The glyph carries the meaning; color only reinforces it.
    fn glyph(self) -> &'static str {
        match self {
            Self::Error | Self::SubAgentFailed => "✗",
            Self::ContextWarning | Self::SubAgentStopped => "⚠",
            Self::Retry => "⟳",
            Self::Cancelled => "■",
            Self::Compaction => "⇄",
            Self::SubAgentDone => "✓",
            Self::Asked => "?",
        }
    }

    fn role(self) -> SemanticRole {
        match self {
            Self::Error | Self::SubAgentFailed => SemanticRole::Error,
            Self::ContextWarning | Self::SubAgentStopped => SemanticRole::Warn,
            Self::Retry => SemanticRole::Pending,
            Self::SubAgentDone => SemanticRole::Ok,
            Self::Asked => SemanticRole::Tool,
            Self::Cancelled | Self::Compaction => SemanticRole::CanvasMuted,
        }
    }
}

/// A muted one-row note between messages; its text wraps like a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    kind: NoticeKind,
    text: String,
}

/// How a thinking block appears above the assistant text (`[ui] show_thinking`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShowThinking {
    /// One `▶ thinking · N words` row; click or `Enter` expands it.
    #[default]
    Collapsed,
    /// Open by default, still collapsible.
    Expanded,
    /// Nothing is rendered.
    Hidden,
}

impl std::str::FromStr for ShowThinking {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "collapsed" => Ok(Self::Collapsed),
            "expanded" => Ok(Self::Expanded),
            "hidden" => Ok(Self::Hidden),
            _ => Err(format!("invalid show_thinking: {s}")),
        }
    }
}

/// Typing indicator animation frames.
const TYPING_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// Braille spinner frames for streaming.
const SPINNER_FRAMES: &[&str] = &["⠁", "⠂", "⠄", "⠂"];

/// A rendered message in the conversation.
#[derive(Debug, Clone)]
pub struct RenderedMessage {
    pub message: Message,
    pub tool_calls: Vec<RenderedToolCall>,
    pub tool_results: Vec<RenderedToolResult>,
    pub is_streaming: bool,
    pub stream_cursor_pos: usize,
    pub last_update: Instant,
    /// The user's choice for the thinking block; `None` follows `show_thinking`.
    pub thinking_open: Option<bool>,
    /// Built from `thinking` events; the final `message` event replaces it.
    pub thinking_pending: bool,
    /// Set when this item is a notice rather than a message; `message.content` repeats its text.
    pub notice: Option<Notice>,
}

/// A tool call being rendered.
#[derive(Debug, Clone)]
pub struct RenderedToolCall {
    pub call: ToolCall,
    pub status: ToolCallStatus,
    pub expanded: bool,
    /// What an `edit`/`write`/`delete` call changes; shown instead of the JSON arguments.
    pub diff: Option<FileDiff>,
    /// Show every diff row instead of the first [`DIFF_ROWS`].
    pub show_all: bool,
}

impl RenderedToolCall {
    /// Whether an expanded diff is cut by the row cap (counted before wrapping).
    fn has_hidden_rows(&self) -> bool {
        !self.show_all
            && self
                .diff
                .as_ref()
                .is_some_and(|d| d.unified.lines().count() > DIFF_ROWS)
    }
}

/// A tool result being rendered.
#[derive(Debug, Clone)]
pub struct RenderedToolResult {
    pub result: ToolResult,
    pub expanded: bool,
}

/// What a clickable row of a message does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeaderKind {
    /// Thinking block header: expand or collapse it.
    Thinking,
    /// Tool call header: expand or collapse it.
    Call,
    /// Tool result header: expand or collapse it.
    Result,
    /// "… N more" row under a diff: show every row.
    MoreRows,
}

/// `(line within the message, kind, index)` of a clickable tool call/result row.
type HeaderLine = (usize, HeaderKind, usize);

/// A rendered message item and its tool call/result header lines.
type MessageItem<'a> = (ListItem<'a>, Vec<HeaderLine>);

/// Conversation pane state.
#[derive(Debug)]
pub struct ConversationPane {
    messages: VecDeque<RenderedMessage>,
    list_state: ListState,
    hits: ListHits,
    /// The "Jump to latest" button from the last render (empty when not shown).
    jump_hit: RRect,
    headers: Vec<Vec<HeaderLine>>,
    /// Diffs by tool call id that arrived before the call's row.
    pending_diffs: std::collections::HashMap<String, FileDiff>,
    /// Open questions by id, until their answer turns them into a notice.
    open_questions: std::collections::HashMap<String, String>,
    auto_scroll: bool,
    typing_indicator: bool,
    typing_frame: usize,
    spinner_frame: usize,
    last_typing_tick: Instant,
    theme: Arc<Theme>,
    reduced_motion: bool,
    show_thinking: ShowThinking,
    #[cfg(feature = "markdown")]
    render_mode: RenderMode,
}

impl ConversationPane {
    pub fn new(theme: Arc<Theme>) -> Self {
        let reduced_motion = theme.reduced_motion.enabled;
        Self {
            messages: VecDeque::with_capacity(MAX_MESSAGES),
            list_state: ListState::default(),
            hits: ListHits::default(),
            jump_hit: RRect::default(),
            headers: Vec::new(),
            pending_diffs: std::collections::HashMap::new(),
            open_questions: std::collections::HashMap::new(),
            auto_scroll: true,
            typing_indicator: false,
            typing_frame: 0,
            spinner_frame: 0,
            last_typing_tick: Instant::now(),
            theme,
            reduced_motion,
            show_thinking: ShowThinking::default(),
            #[cfg(feature = "markdown")]
            render_mode: RenderMode::Auto,
        }
    }

    /// Set how thinking blocks are shown (`Hidden` renders nothing, also for blocks already built).
    pub fn set_show_thinking(&mut self, mode: ShowThinking) {
        self.show_thinking = mode;
    }

    /// Rebuild the pane from a resumed session's messages (user and assistant text, with
    /// the thinking each assistant message carries).
    pub fn load_history(&mut self, messages: &[Message]) {
        for msg in messages {
            self.load_message(msg);
        }
        self.scroll_to_bottom();
    }

    /// Rebuild the pane from a resumed session's logged events: messages as in
    /// [`load_history`](Self::load_history), plus the notices (errors, retries, compaction…)
    /// at the points where they happened. Other events are ignored.
    pub fn load_events(&mut self, events: &[Event]) {
        for event in events {
            match event {
                Event::Message(msg) => self.load_message(msg),
                other => self.add_notice(other),
            }
        }
        self.scroll_to_bottom();
    }

    fn load_message(&mut self, msg: &Message) {
        let shown = match msg.role {
            MessageRole::User => true,
            MessageRole::Assistant => {
                !msg.content.is_empty()
                    || msg
                        .thinking
                        .as_deref()
                        .is_some_and(|t| !t.trim().is_empty())
            }
            MessageRole::System | MessageRole::Tool => false,
        };
        if shown {
            self.add_message(msg.clone());
        }
    }

    /// Set the markdown render mode (feature-gated).
    #[cfg(feature = "markdown")]
    pub fn set_render_mode(&mut self, mode: RenderMode) {
        self.render_mode = mode;
    }

    /// Set the theme (for runtime theme switching).
    pub fn set_theme(&mut self, theme: Arc<Theme>) {
        self.reduced_motion = theme.reduced_motion.enabled;
        self.theme = theme;
    }

    /// Set reduced motion mode.
    pub fn set_reduced_motion(&mut self, enabled: bool) {
        self.reduced_motion = enabled;
    }

    /// Handle an event from the event stream.
    pub fn handle_event(&mut self, event: &Event) {
        match event {
            Event::Message(msg) => self.add_message(msg.clone()),
            Event::Token(token) => self.append_token(&token.delta),
            Event::Thinking(thinking) => self.append_thinking(&thinking.content, thinking.ts),
            // A retried attempt starts over, so its partial thinking is dropped.
            Event::ModelCall(call) if call.retried => {
                self.drop_pending_thinking();
                self.add_notice(event);
            }
            Event::Interrupted(_) | Event::Error(_) => {
                self.settle_pending_thinking();
                self.add_notice(event);
            }
            Event::Compaction(_)
            | Event::ContextWarning(_)
            | Event::Question(_)
            | Event::Answer(_)
            | Event::SubAgentComplete(_)
            | Event::SubAgentError(_) => self.add_notice(event),
            Event::ToolCall(call) => self.add_or_update_tool_call(call.clone()),
            Event::ToolResult(result) => self.add_tool_result(result.clone()),
            Event::Diff(event) => self.attach_diff(&event.id, event.diff.clone()),
            Event::Log(log) if log.level == crate::events::LogLevel::Info => {
                // Could add system messages to conversation
            }
            _ => {}
        }
    }

    /// Index of the newest item that is a message rather than a notice. Streaming text, tool
    /// calls and results belong to it even when a notice arrived after it.
    fn last_message_index(&self) -> Option<usize> {
        self.messages.iter().rposition(|m| m.notice.is_none())
    }

    /// Show the notice an event stands for, if it stands for one. Consecutive retries of a
    /// call update one row, and a repeated cancellation shows once.
    fn add_notice(&mut self, event: &Event) {
        let (kind, text) = match event {
            // A question shows nothing until it is resolved; the card is the live view.
            Event::Question(q) => {
                if self.open_questions.len() >= MAX_OPEN_QUESTIONS {
                    self.open_questions.clear();
                }
                self.open_questions.insert(q.id.clone(), q.question.clone());
                return;
            }
            Event::Answer(a) => match self.open_questions.remove(&a.id) {
                Some(question) => (NoticeKind::Asked, asked_text(&question, a)),
                None => return,
            },
            other => match notice_for(other) {
                Some(notice) => notice,
                None => return,
            },
        };
        if let Some(last) = self.messages.back_mut()
            && let Some(notice) = &mut last.notice
            && notice.kind == kind
        {
            match kind {
                NoticeKind::Retry => {
                    last.message.content.clone_from(&text);
                    notice.text = text;
                    return;
                }
                NoticeKind::Cancelled => return,
                _ => {}
            }
        }
        self.messages.push_back(RenderedMessage {
            message: Message {
                role: MessageRole::System,
                content: text.clone(),
                tool_calls: None,
                tool_call_id: None,
                ts: 0,
                thinking: None,
                extras: Default::default(),
            },
            tool_calls: Vec::new(),
            tool_results: Vec::new(),
            is_streaming: false,
            stream_cursor_pos: 0,
            last_update: Instant::now(),
            thinking_open: None,
            thinking_pending: false,
            notice: Some(Notice { kind, text }),
        });
        if self.messages.len() > MAX_MESSAGES {
            self.messages.pop_front();
        }
        if self.auto_scroll {
            self.scroll_to_bottom();
        }
    }

    /// Add a new message to the conversation. An assistant message replaces the block
    /// streamed from `thinking` events for the same model call, keeping its open state.
    fn add_message(&mut self, message: Message) {
        let mut rendered = RenderedMessage {
            message,
            tool_calls: Vec::new(),
            tool_results: Vec::new(),
            is_streaming: false,
            stream_cursor_pos: 0,
            last_update: Instant::now(),
            thinking_open: None,
            thinking_pending: false,
            notice: None,
        };

        if rendered.message.role == MessageRole::Assistant
            && let Some(idx) = self.last_message_index()
            && self.messages[idx].thinking_pending
            && let Some(pending) = self.messages.remove(idx)
        {
            rendered.thinking_open = pending.thinking_open;
        }

        self.messages.push_back(rendered);
        if self.messages.len() > MAX_MESSAGES {
            self.messages.pop_front();
        }

        if self.auto_scroll {
            self.scroll_to_bottom();
        }
    }

    /// Stream a thinking delta into the block above the answer that is being generated.
    fn append_thinking(&mut self, delta: &str, ts: u64) {
        if self.show_thinking == ShowThinking::Hidden || delta.is_empty() {
            return;
        }
        let last_message = self.last_message_index();
        match last_message.and_then(|i| self.messages.get_mut(i)) {
            Some(last) if last.thinking_pending => {
                last.message
                    .thinking
                    .get_or_insert_with(String::new)
                    .push_str(delta);
                last.last_update = Instant::now();
            }
            _ => {
                self.messages.push_back(RenderedMessage {
                    message: Message {
                        role: MessageRole::Assistant,
                        content: String::new(),
                        tool_calls: None,
                        tool_call_id: None,
                        ts,
                        thinking: Some(delta.to_string()),
                        extras: Default::default(),
                    },
                    tool_calls: Vec::new(),
                    tool_results: Vec::new(),
                    is_streaming: false,
                    stream_cursor_pos: 0,
                    last_update: Instant::now(),
                    thinking_open: None,
                    thinking_pending: true,
                    notice: None,
                });
                if self.messages.len() > MAX_MESSAGES {
                    self.messages.pop_front();
                }
            }
        }
        if self.auto_scroll {
            self.scroll_to_bottom();
        }
    }

    /// Remove the block of an attempt that is being retried.
    fn drop_pending_thinking(&mut self) {
        if let Some(idx) = self.last_message_index()
            && self.messages[idx].thinking_pending
        {
            self.messages.remove(idx);
        }
    }

    /// The turn ended without a final message: keep what streamed, but it is no longer live.
    fn settle_pending_thinking(&mut self) {
        if let Some(idx) = self.last_message_index() {
            self.messages[idx].thinking_pending = false;
        }
    }

    /// Append a streaming token delta to the last assistant message.
    fn append_token(&mut self, delta: &str) {
        if let Some(idx) = self.last_message_index()
            && let Some(last) = self.messages.get_mut(idx)
            && last.message.role == MessageRole::Assistant
        {
            last.message.content.push_str(delta);
            last.is_streaming = true;
            last.last_update = Instant::now();
            last.stream_cursor_pos = last.message.content.len();
        }
    }

    /// Add or update a tool call.
    fn add_or_update_tool_call(&mut self, call: ToolCall) {
        if let Some(idx) = self.last_message_index()
            && let Some(last) = self.messages.get_mut(idx)
            && last.message.role == MessageRole::Assistant
        {
            // Find existing tool call or add new
            if let Some(existing) = last.tool_calls.iter_mut().find(|tc| tc.call.id == call.id) {
                existing.call = call.clone();
                existing.status = call.status;
            } else {
                let diff = self.pending_diffs.remove(&call.id);
                last.tool_calls.push(RenderedToolCall {
                    call,
                    status: ToolCallStatus::Pending,
                    expanded: false,
                    diff,
                    show_all: false,
                });
            }
            last.last_update = Instant::now();
        }
    }

    /// Attach a diff to its tool call, or hold it until the call's row appears.
    fn attach_diff(&mut self, id: &str, diff: FileDiff) {
        let call = self
            .messages
            .iter_mut()
            .rev()
            .flat_map(|m| m.tool_calls.iter_mut())
            .find(|tc| tc.call.id == id);
        match call {
            Some(call) => call.diff = Some(diff),
            None => {
                if self.pending_diffs.len() >= MAX_PENDING_DIFFS {
                    self.pending_diffs.clear();
                }
                self.pending_diffs.insert(id.to_string(), diff);
            }
        }
    }

    /// Add a tool result.
    fn add_tool_result(&mut self, result: ToolResult) {
        if let Some(idx) = self.last_message_index()
            && let Some(last) = self.messages.get_mut(idx)
            && last.message.role == MessageRole::Assistant
        {
            last.tool_results.push(RenderedToolResult {
                result,
                expanded: false,
            });
            last.last_update = Instant::now();
        }
    }

    /// Set typing indicator (model is thinking between tokens).
    pub fn set_typing_indicator(&mut self, typing: bool) {
        self.typing_indicator = typing;
        if typing {
            self.last_typing_tick = Instant::now();
        }
    }

    /// Update animation frames (call periodically).
    pub fn tick(&mut self) {
        let now = Instant::now();

        // Typing indicator animation
        if self.typing_indicator
            && !self.reduced_motion
            && now.duration_since(self.last_typing_tick) >= Duration::from_millis(60)
        {
            self.typing_frame = (self.typing_frame + 1) % TYPING_FRAMES.len();
            self.last_typing_tick = now;
        }

        // Spinner animation for streaming
        if !self.reduced_motion {
            // Update spinner based on streaming messages
            let has_streaming = self.messages.iter().any(|m| m.is_streaming);
            if has_streaming {
                self.spinner_frame = (self.spinner_frame + 1) % SPINNER_FRAMES.len();
            }
        }

        // Auto-hide typing indicator after timeout
        if self.typing_indicator
            && now.duration_since(self.last_typing_tick) > Duration::from_secs(2)
        {
            self.typing_indicator = false;
        }
    }

    /// Scroll up by one message.
    pub fn scroll_up(&mut self) {
        self.auto_scroll = false;
        let i = self
            .list_state
            .selected()
            .unwrap_or(self.messages.len().saturating_sub(1));
        if i > 0 {
            self.list_state.select(Some(i - 1));
        }
    }

    /// Scroll down by one message.
    pub fn scroll_down(&mut self) {
        let i = self.list_state.selected().unwrap_or(0);
        if i + 1 < self.messages.len() {
            self.list_state.select(Some(i + 1));
        } else {
            self.scroll_to_bottom();
        }
    }

    /// Scroll to bottom (latest message).
    pub fn scroll_to_bottom(&mut self) {
        self.auto_scroll = true;
        if !self.messages.is_empty() {
            self.list_state.select(Some(self.messages.len() - 1));
        }
    }

    /// Scroll page up.
    pub fn scroll_page_up(&mut self, page_size: usize) {
        self.auto_scroll = false;
        let i = self
            .list_state
            .selected()
            .unwrap_or(self.messages.len().saturating_sub(1));
        let new_i = i.saturating_sub(page_size);
        self.list_state.select(Some(new_i));
    }

    /// Scroll page down.
    pub fn scroll_page_down(&mut self, page_size: usize) {
        let i = self.list_state.selected().unwrap_or(0);
        let last = self.messages.len().saturating_sub(1);
        let new_i = (i + page_size).min(last);
        self.list_state.select(Some(new_i));
        if new_i == last {
            self.scroll_to_bottom();
        }
    }

    /// Toggle expansion of a tool call/result at the given message index.
    pub fn toggle_expand(&mut self, msg_idx: usize, is_tool_call: bool, item_idx: usize) {
        if let Some(msg) = self.messages.get_mut(msg_idx) {
            if is_tool_call {
                if let Some(tc) = msg.tool_calls.get_mut(item_idx) {
                    tc.expanded = !tc.expanded;
                }
            } else if let Some(tr) = msg.tool_results.get_mut(item_idx) {
                tr.expanded = !tr.expanded;
            }
        }
    }

    /// Show every row of a tool call's diff.
    fn show_all_rows(&mut self, msg_idx: usize, call_idx: usize) {
        if let Some(tc) = self
            .messages
            .get_mut(msg_idx)
            .and_then(|m| m.tool_calls.get_mut(call_idx))
        {
            tc.show_all = true;
        }
    }

    /// Keyboard equivalent of clicking the rows of the selected message: open its thinking
    /// block, then expand its tool calls, then show every diff row where one was cut, then
    /// collapse them all again.
    pub fn toggle_selected(&mut self) {
        let mode = self.show_thinking;
        let Some(msg) = self
            .list_state
            .selected()
            .and_then(|i| self.messages.get_mut(i))
        else {
            return;
        };
        let has_thinking = mode != ShowThinking::Hidden && thinking_text(msg).is_some();
        if has_thinking && !thinking_is_open(msg, mode) {
            msg.thinking_open = Some(true);
        } else if msg.tool_calls.iter().any(|tc| !tc.expanded) {
            msg.tool_calls.iter_mut().for_each(|tc| tc.expanded = true);
        } else if msg.tool_calls.iter().any(|tc| tc.has_hidden_rows()) {
            msg.tool_calls.iter_mut().for_each(|tc| tc.show_all = true);
        } else {
            if has_thinking {
                msg.thinking_open = Some(false);
            }
            for tc in &mut msg.tool_calls {
                tc.expanded = false;
                tc.show_all = false;
            }
        }
    }

    /// Open or close a message's thinking block.
    fn toggle_thinking(&mut self, msg_idx: usize) {
        let mode = self.show_thinking;
        if let Some(msg) = self.messages.get_mut(msg_idx) {
            msg.thinking_open = Some(!thinking_is_open(msg, mode));
        }
    }

    /// Forget mouse regions (pane not drawn this frame).
    pub fn clear_hits(&mut self) {
        self.hits.clear();
        self.jump_hit = RRect::default();
    }

    /// Handle a mouse event. Wheel scrolls by message; a left click selects a message and,
    /// when it lands on a tool call/result header, expands or collapses it.
    /// Returns true if the pointer was over this pane.
    pub fn handle_mouse(&mut self, mouse: crossterm::event::MouseEvent) -> bool {
        use crossterm::event::{MouseButton, MouseEventKind};
        if !self.hits.contains(mouse.column, mouse.row) {
            return false;
        }
        match mouse.kind {
            MouseEventKind::ScrollUp => self.scroll_up(),
            MouseEventKind::ScrollDown => self.scroll_down(),
            MouseEventKind::Down(MouseButton::Left)
                if super::rect_contains(self.jump_hit, mouse.column, mouse.row) =>
            {
                self.scroll_to_bottom();
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some((idx, line)) = self.hits.item_at(mouse.column, mouse.row) {
                    self.auto_scroll = false;
                    self.list_state.select(Some(idx));
                    let header = self.headers.get(idx).and_then(|hs| {
                        hs.iter()
                            .find(|(l, _, _)| *l == line as usize)
                            .map(|&(_, kind, item)| (kind, item))
                    });
                    if let Some((kind, item)) = header {
                        match kind {
                            HeaderKind::Thinking => self.toggle_thinking(idx),
                            HeaderKind::Call => self.toggle_expand(idx, true, item),
                            HeaderKind::Result => self.toggle_expand(idx, false, item),
                            HeaderKind::MoreRows => self.show_all_rows(idx, item),
                        }
                    }
                }
            }
            _ => {}
        }
        true
    }

    /// Render the conversation pane.
    pub fn render(&mut self, area: RRect, buf: &mut Buffer) {
        // Borders (2) + horizontal padding (2) + the selection marker's column (2).
        let wrap_width = (area.width as usize).saturating_sub(6).max(1);
        let (items, headers): (Vec<ListItem>, Vec<Vec<HeaderLine>>) = self
            .messages
            .iter()
            .enumerate()
            .map(|(idx, msg)| self.render_message(idx, msg, wrap_width))
            .unzip();
        let heights: Vec<usize> = items.iter().map(ListItem::height).collect();

        let block = Block::default()
            .title(" Conversation ")
            .title_style(self.theme.title_style())
            .borders(Borders::ALL)
            .padding(ratatui::widgets::Padding::horizontal(1))
            .border_style(self.theme.style(SemanticRole::CanvasBorder))
            .style(self.theme.style(SemanticRole::CanvasBg));

        let list = List::new(items)
            .block(block.clone())
            .highlight_style(
                Style::default()
                    .bg(self.theme.color(SemanticRole::CanvasBorder))
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("► ")
            .highlight_spacing(ratatui::widgets::HighlightSpacing::Always);

        // The block is drawn at `area` itself, so every pane's frame is flush with its region.
        let list_area = area;
        let content = block.inner(area);

        // We need to render the list and track scroll position
        // For now, render the list widget directly
        let mut state = self.list_state.clone();
        ratatui::widgets::StatefulWidget::render(list, list_area, buf, &mut state);
        self.hits
            .record(content, state.offset(), heights.iter().copied());
        self.headers = headers;
        self.list_state = state;
        self.render_jump_to_latest(content, &heights, buf);

        // Render scrollbar if needed
        if self.messages.len() as u16 > content.height {
            let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(Some("▲"))
                .end_symbol(Some("▼"))
                .track_symbol(Some("│"))
                .thumb_symbol("█");
            let mut scrollbar_state = ratatui::widgets::ScrollbarState::new(self.messages.len())
                .position(self.list_state.selected().unwrap_or(0));
            ratatui::widgets::StatefulWidget::render(scrollbar, area, buf, &mut scrollbar_state);
        }
    }

    /// While scrolled away from the newest message, float a clickable "Jump to latest"
    /// button over the bottom-right corner of content.
    fn render_jump_to_latest(&mut self, content: RRect, heights: &[usize], buf: &mut Buffer) {
        self.jump_hit = RRect::default();
        let offset = self.list_state.offset();
        let mut used = 0;
        let mut last_visible = offset;
        for (i, h) in heights.iter().enumerate().skip(offset) {
            if used + h > content.height as usize {
                break;
            }
            used += h;
            last_visible = i;
        }
        let latest_visible = last_visible + 1 >= heights.len();
        if self.auto_scroll || latest_visible || content.height < 2 {
            return;
        }
        let label = " ↓ Jump to latest · Ctrl+End ";
        let w = label.chars().count() as u16;
        if w > content.width {
            return;
        }
        let (x, y) = (
            content.x + content.width - w,
            content.y + content.height - 1,
        );
        buf.set_string(x, y, label, self.chip_style(SemanticRole::Tool));
        self.jump_hit = RRect::new(x, y, w, 1);
    }

    /// Render a single message as a ListItem, plus the item-relative lines of its
    /// tool call/result headers as `(line, is_call, index)` for mouse hit-testing.
    fn render_message(&self, idx: usize, msg: &RenderedMessage, width: usize) -> MessageItem<'_> {
        if let Some(notice) = &msg.notice {
            return (
                ListItem::new(self.notice_rows(notice, width))
                    .style(self.theme.style(SemanticRole::CanvasBg)),
                Vec::new(),
            );
        }
        let mut lines = Vec::new();
        let mut headers = Vec::new();

        // Role chip + content
        match msg.message.role {
            MessageRole::User => {
                lines.push(Line::from(vec![
                    Span::styled(" user ", self.chip_style(SemanticRole::User)),
                    Span::raw(" "),
                    Span::styled(
                        msg.message.content.clone(),
                        self.theme.style(SemanticRole::User),
                    ),
                ]));
            }
            MessageRole::Assistant => {
                let chip_spans = vec![
                    Span::styled(" assistant ", self.chip_style(SemanticRole::Assistant)),
                    Span::raw(" "),
                ];

                // The thinking block sits above the text; the chip leads whichever comes first.
                let mut thinking = self.thinking_rows(msg, width);
                let has_thinking = !thinking.is_empty();
                let content = self.assistant_lines(msg, width, has_thinking);
                if has_thinking {
                    headers.push((0, HeaderKind::Thinking, 0));
                    let mut first = chip_spans;
                    first.extend(thinking.remove(0).spans);
                    lines.push(Line::from(first));
                    lines.extend(thinking);
                    lines.extend(content);
                } else if let Some((first_line, rest)) = content.split_first() {
                    let mut first = chip_spans;
                    first.extend(first_line.spans.iter().cloned());
                    lines.push(Line::from(first));
                    lines.extend(rest.iter().cloned());
                }
            }
            MessageRole::Tool => {
                lines.push(Line::from(vec![
                    Span::styled(" tool ", self.chip_style(SemanticRole::Tool)),
                    Span::raw(" "),
                    Span::styled(
                        msg.message.content.clone(),
                        self.theme.style(SemanticRole::System),
                    ),
                ]));
            }
            MessageRole::System => {
                lines.push(Line::from(vec![
                    Span::styled(" system ", self.chip_style(SemanticRole::System)),
                    Span::raw(" "),
                    Span::styled(
                        msg.message.content.clone(),
                        self.theme.style(SemanticRole::System),
                    ),
                ]));
            }
        }

        // Tool calls
        let mut lines = wrap_block(lines, width, true);
        for (tc_idx, tc) in msg.tool_calls.iter().enumerate() {
            headers.push((lines.len(), HeaderKind::Call, tc_idx));
            lines.extend(wrap_block(
                self.render_tool_call(idx, tc_idx, tc),
                width,
                false,
            ));
            if let (true, Some(diff)) = (tc.expanded, &tc.diff) {
                let limit = (!tc.show_all).then_some(DIFF_ROWS);
                let rows = diff_view::render_rows(&self.theme, diff, width, DIFF_INDENT, limit);
                lines.extend(rows.lines);
                if rows.hidden > 0 {
                    headers.push((lines.len(), HeaderKind::MoreRows, tc_idx));
                    lines.extend(wrap_block(
                        vec![diff_view::more_row(&self.theme, rows.hidden, DIFF_INDENT)],
                        width,
                        false,
                    ));
                }
            }
        }

        // Tool results
        for (tr_idx, tr) in msg.tool_results.iter().enumerate() {
            headers.push((lines.len(), HeaderKind::Result, tr_idx));
            lines.extend(wrap_block(
                self.render_tool_result(idx, tr_idx, tr),
                width,
                false,
            ));
        }

        // Truncate if too many lines (unless the user asked for whole diffs)
        if lines.len() > MAX_MESSAGE_LINES && !msg.tool_calls.iter().any(|tc| tc.show_all) {
            lines.truncate(MAX_MESSAGE_LINES);
            lines.push(Line::from(vec![Span::styled(
                "... (truncated) ",
                self.theme.style(SemanticRole::CanvasMuted),
            )]));
        }

        (
            ListItem::new(lines).style(self.theme.style(SemanticRole::CanvasBg)),
            headers,
        )
    }

    /// Rows of an assistant message's text, without the role chip.
    fn assistant_lines(
        &self,
        msg: &RenderedMessage,
        width: usize,
        has_thinking: bool,
    ) -> Vec<Line<'static>> {
        #[cfg(not(feature = "markdown"))]
        let _ = width;
        if msg.message.content.is_empty() && !msg.is_streaming && has_thinking {
            return Vec::new();
        }
        if msg.is_streaming {
            // Streaming: show content + cursor (plain text during streaming)
            let content = msg.message.content.clone();
            let cursor_pos = msg.stream_cursor_pos.min(content.len());
            let before = content[..cursor_pos].to_string();
            let after = if cursor_pos < content.len() {
                content[cursor_pos..].to_string()
            } else {
                String::new()
            };

            let mut spans = vec![Span::styled(
                before,
                self.theme.style(SemanticRole::CanvasFg),
            )];

            // Blinking cursor
            if !self.reduced_motion
                && (Instant::now().elapsed().as_millis() / 500).is_multiple_of(2)
            {
                spans.push(Span::styled(
                    "█",
                    self.theme
                        .style(SemanticRole::CanvasFg)
                        .add_modifier(Modifier::SLOW_BLINK),
                ));
            } else if self.reduced_motion {
                spans.push(Span::styled("|", self.theme.style(SemanticRole::CanvasFg)));
            }

            if !after.is_empty() {
                spans.push(Span::styled(
                    after,
                    self.theme.style(SemanticRole::CanvasFg),
                ));
            }

            // Typing indicator
            if self.typing_indicator && !self.reduced_motion {
                spans.push(Span::raw(" "));
                spans.push(Span::styled(
                    TYPING_FRAMES[self.typing_frame],
                    self.theme.style(SemanticRole::Pending),
                ));
            } else if self.typing_indicator && self.reduced_motion {
                spans.push(Span::raw(" …"));
            }

            return vec![Line::from(spans)];
        }

        // Non-streaming: render with markdown if enabled
        #[cfg(feature = "markdown")]
        {
            render_markdown(
                &msg.message.content,
                &self.theme,
                width as u16,
                self.render_mode,
            )
        }
        #[cfg(not(feature = "markdown"))]
        {
            vec![Line::from(Span::styled(
                msg.message.content.clone(),
                self.theme.style(SemanticRole::CanvasFg),
            ))]
        }
    }

    /// A notice: its glyph, then the text wrapped under it. Errors keep the error color so
    /// they stand out; every other notice is muted.
    fn notice_rows(&self, notice: &Notice, width: usize) -> Vec<Line<'static>> {
        let text_role = if matches!(notice.kind, NoticeKind::Error | NoticeKind::SubAgentFailed) {
            SemanticRole::Error
        } else {
            SemanticRole::CanvasMuted
        };
        let glyph = Span::styled(notice.kind.glyph(), self.theme.style(notice.kind.role()));
        let hang = glyph.width() + 1;
        let line = Line::from(vec![
            glyph,
            Span::raw(" "),
            Span::styled(notice.text.clone(), self.theme.style(text_role)),
        ]);
        super::wrap_line(line, width, 2, hang)
    }

    /// The thinking block of an assistant message: a header row, plus the text while open.
    /// Muted and italic, never part of the visible output. Empty when there is nothing to
    /// show or `show_thinking` is `hidden`.
    fn thinking_rows(&self, msg: &RenderedMessage, width: usize) -> Vec<Line<'static>> {
        if self.show_thinking == ShowThinking::Hidden {
            return Vec::new();
        }
        let Some(text) = thinking_text(msg) else {
            return Vec::new();
        };
        let open = thinking_is_open(msg, self.show_thinking);
        let live = msg.thinking_pending && msg.message.content.is_empty();
        let words = text.split_whitespace().count();
        let unit = if words == 1 { "word" } else { "words" };
        let label = if live { "thinking…" } else { "thinking" };
        let style = self
            .theme
            .style(SemanticRole::CanvasMuted)
            .add_modifier(Modifier::ITALIC);

        let glyph = if open { "▼" } else { "▶" };
        let mut rows = vec![Line::from(Span::styled(
            format!("{glyph} {label} · {words} {unit}"),
            style,
        ))];
        if open {
            let body: Vec<Line<'static>> = text
                .lines()
                .map(|l| {
                    Line::from(vec![
                        Span::raw(THINKING_INDENT),
                        Span::styled(diff_view::clean(l), style),
                    ])
                })
                .collect();
            let mut body = wrap_block(body, width, false);
            if body.len() > THINKING_ROWS {
                let skipped = body.len() - THINKING_ROWS;
                body.drain(..skipped);
                body.insert(
                    0,
                    Line::from(vec![
                        Span::raw(THINKING_INDENT),
                        Span::styled(format!("… {skipped} earlier lines"), style),
                    ]),
                );
            }
            rows.extend(body);
        }
        rows
    }

    /// Render a tool call.
    fn render_tool_call(
        &self,
        _msg_idx: usize,
        _tc_idx: usize,
        tc: &RenderedToolCall,
    ) -> Vec<Line<'_>> {
        let mut lines = Vec::new();
        let indent = "  │ ";
        let expanded = tc.expanded;

        // Status badge
        let (status_glyph, status_role) = match tc.status {
            ToolCallStatus::Pending => ("⟳", SemanticRole::Pending),
            ToolCallStatus::Ok => ("✓", SemanticRole::Ok),
            ToolCallStatus::Error => ("✗", SemanticRole::Error),
        };

        let expand_glyph = if expanded { "▼" } else { "▶" };

        let mut header = vec![
            Span::raw(indent),
            Span::styled(expand_glyph, self.theme.style(SemanticRole::CanvasMuted)),
            Span::raw(" "),
            Span::styled(status_glyph, self.theme.style(status_role)),
            Span::raw(" "),
            Span::styled(tc.call.name.clone(), self.chip_style(SemanticRole::Tool)),
        ];
        if let Some(diff) = &tc.diff {
            header.push(Span::raw(" "));
            header.extend(diff_view::summary_spans(&self.theme, diff));
        }
        header.push(Span::raw(" "));
        header.push(Span::styled(
            format!("({})", tc.call.id),
            self.theme.style(SemanticRole::CanvasMuted),
        ));
        lines.push(Line::from(header));

        // A diff (rendered by the caller) replaces the raw arguments.
        if expanded && tc.diff.is_none() {
            let args_str = serde_json::to_string_pretty(&tc.call.args).unwrap_or_default();
            for line in args_str.lines().take(20) {
                lines.push(Line::from(vec![
                    Span::raw(indent),
                    Span::raw("  "),
                    Span::styled(
                        line.to_string(),
                        self.theme.style(SemanticRole::CanvasMuted),
                    ),
                ]));
            }
            if args_str.lines().count() > 20 {
                lines.push(Line::from(vec![
                    Span::raw(indent),
                    Span::raw("  "),
                    Span::styled(
                        "... (truncated)",
                        self.theme.style(SemanticRole::CanvasMuted),
                    ),
                ]));
            }
        }

        lines
    }

    /// Render a tool result.
    fn render_tool_result(
        &self,
        _msg_idx: usize,
        _tr_idx: usize,
        tr: &RenderedToolResult,
    ) -> Vec<Line<'_>> {
        let mut lines = Vec::new();
        let indent = "  │ ";
        let expanded = tr.expanded;

        let status_glyph = if tr.result.ok { "✓" } else { "✗" };
        let status_role = if tr.result.ok {
            SemanticRole::Ok
        } else {
            SemanticRole::Error
        };
        let expand_glyph = if expanded { "▼" } else { "▶" };

        lines.push(Line::from(vec![
            Span::raw(indent),
            Span::styled(expand_glyph, self.theme.style(SemanticRole::CanvasMuted)),
            Span::raw(" "),
            Span::styled(status_glyph, self.theme.style(status_role)),
            Span::raw(" "),
            Span::styled(tr.result.name.clone(), self.chip_style(SemanticRole::Tool)),
            Span::raw(" "),
            Span::styled(
                format!("({}ms)", tr.result.duration_ms),
                self.theme.style(SemanticRole::CanvasMuted),
            ),
            if tr.result.truncated {
                Span::styled(" ⟳", self.theme.style(SemanticRole::Warn))
            } else {
                Span::raw("")
            },
        ]));

        if expanded {
            // Show output
            for line in tr.result.output.lines().take(30) {
                lines.push(Line::from(vec![
                    Span::raw(indent),
                    Span::raw("  "),
                    Span::styled(line.to_string(), self.theme.style(SemanticRole::System)),
                ]));
            }
            if tr.result.output.lines().count() > 30 {
                lines.push(Line::from(vec![
                    Span::raw(indent),
                    Span::raw("  "),
                    Span::styled(
                        "... (truncated)",
                        self.theme.style(SemanticRole::CanvasMuted),
                    ),
                ]));
            }
        }

        lines
    }

    /// Get chip style for a semantic role.
    fn chip_style(&self, role: SemanticRole) -> Style {
        let (fg, bg) = match role {
            SemanticRole::User => (SemanticRole::CanvasBg, SemanticRole::User),
            SemanticRole::Assistant => (SemanticRole::CanvasBg, SemanticRole::Assistant),
            SemanticRole::Tool => (SemanticRole::CanvasBg, SemanticRole::Tool),
            SemanticRole::System => (SemanticRole::CanvasBg, SemanticRole::System),
            _ => (SemanticRole::CanvasFg, SemanticRole::CanvasBg),
        };
        Style::default()
            .fg(self.theme.color(fg))
            .bg(self.theme.color(bg))
            .add_modifier(Modifier::BOLD)
    }

    /// Get the number of messages.
    pub fn len(&self) -> usize {
        self.messages.len()
    }

    /// Check if empty.
    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    /// Get selected message index.
    pub fn selected(&self) -> Option<usize> {
        self.list_state.selected()
    }

    /// Scroll to the first message (top).
    pub fn scroll_to_top(&mut self) {
        self.auto_scroll = false;
        if !self.messages.is_empty() {
            self.list_state.select(Some(0));
        }
    }
}

/// The readable thinking of a message, if it has any.
fn thinking_text(msg: &RenderedMessage) -> Option<&str> {
    msg.message
        .thinking
        .as_deref()
        .filter(|t| !t.trim().is_empty())
}

/// Whether a message's thinking block is open: the user's choice, else the configured default.
fn thinking_is_open(msg: &RenderedMessage, mode: ShowThinking) -> bool {
    msg.thinking_open.unwrap_or(mode == ShowThinking::Expanded)
}

/// What an event shows as a notice, if anything. Token counts are the harness's estimates.
fn notice_for(event: &Event) -> Option<(NoticeKind, String)> {
    Some(match event {
        Event::Error(e) => (
            NoticeKind::Error,
            format!("{} — {}", e.code, one_line(&e.message, None)),
        ),
        Event::Interrupted(_) => (NoticeKind::Cancelled, "Turn cancelled".to_string()),
        Event::ModelCall(call) if call.retried => (NoticeKind::Retry, retry_text(call)),
        Event::ContextWarning(w) => (NoticeKind::ContextWarning, context_text(w)),
        Event::Compaction(c) => (NoticeKind::Compaction, compaction_text(c)),
        Event::SubAgentComplete(c) => (
            if c.result.ok {
                NoticeKind::SubAgentDone
            } else {
                NoticeKind::SubAgentStopped
            },
            format!("{} · see FleetView", one_line(&c.summary, None)),
        ),
        Event::SubAgentError(e) => (NoticeKind::SubAgentFailed, subagent_error_text(e)),
        _ => return None,
    })
}

fn retry_text(call: &ModelCall) -> String {
    let reason = call
        .error
        .as_deref()
        .map(|e| one_line(e, Some(RETRY_REASON_CHARS)))
        .filter(|r| !r.is_empty());
    let head = match call.retry_limit {
        Some(max) => format!("Retry {}/{max}", call.attempt + 1),
        None => "Retrying".to_string(),
    };
    match reason {
        Some(reason) => format!("{head}: {reason}"),
        None => head,
    }
}

fn context_text(w: &ContextWarning) -> String {
    let pct = (w.used_tokens * 100).checked_div(w.max_tokens).unwrap_or(0);
    let lead = match w.level {
        ContextWarningLevel::Warning => "Context nearly full",
        ContextWarningLevel::Critical => "Context almost out",
    };
    format!(
        "{lead}: {pct}% (about {} of {} tokens, estimated) · /compact frees space",
        tokens_short(w.used_tokens),
        tokens_short(w.max_tokens)
    )
}

fn compaction_text(c: &CompactionEvent) -> String {
    let (before, after) = (tokens_short(c.tokens_before), tokens_short(c.tokens_after));
    if c.strategy == CompactionStrategy::Prune {
        return format!("Pruned old tool output {before} → {after} tokens (estimated)");
    }
    let n = c.messages_removed;
    let unit = if n == 1 { "message" } else { "messages" };
    format!("Compacted {before} → {after} tokens ({n} {unit} summarized, estimated)")
}

/// `asked: <question> → <answer>`, the collapsed form of a resolved question.
fn asked_text(question: &str, answer: &Answer) -> String {
    let outcome = match (answer.status, answer.answer.as_deref()) {
        (AnswerStatus::Answered, Some(text)) => one_line(text, Some(ASKED_CHARS)),
        (AnswerStatus::Answered, None) => "(empty answer)".to_string(),
        (AnswerStatus::Cancelled, _) => "(cancelled)".to_string(),
        (AnswerStatus::Unavailable, _) => "(no user available)".to_string(),
    };
    format!(
        "asked: {} → {outcome}",
        one_line(question, Some(ASKED_CHARS))
    )
}

fn subagent_error_text(e: &SubAgentError) -> String {
    format!(
        "Sub-agent '{}' failed ({}): {} · see FleetView",
        e.subagent_id,
        e.code,
        one_line(&e.message, None)
    )
}

/// `820`, `8.2k`, `82k`.
fn tokens_short(n: usize) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..10_000 => format!("{:.1}k", n as f64 / 1_000.0),
        _ => format!("{}k", (n + 500) / 1_000),
    }
}

/// Notice text on one logical row: control characters become `·` and whitespace runs one
/// space. A `limit` cuts at that many characters with an explicit `…`.
fn one_line(text: &str, limit: Option<usize>) -> String {
    let cleaned = diff_view::clean(&text.replace(['\n', '\r'], " "));
    let joined = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    match limit {
        Some(max) if joined.chars().count() > max => {
            let cut: String = joined.chars().take(max).collect();
            format!("{}…", cut.trim_end())
        }
        _ => joined,
    }
}

/// Wrap a message's lines to `width` cells. With `chip`, the first line starts with a role
/// chip and a spacer: they stay together and set the hanging indent. Other lines hang under
/// their own leading indent (spaces, `│`, a bullet).
fn wrap_block<'a>(lines: Vec<Line<'a>>, width: usize, chip: bool) -> Vec<Line<'a>> {
    lines
        .into_iter()
        .enumerate()
        .flat_map(|(i, line)| {
            let (keep, hang) = if chip && i == 0 {
                (2, line.spans.first().map_or(0, Span::width) + 1)
            } else {
                let plain: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
                let lead = plain.chars().take_while(|c| matches!(c, ' ' | '│')).count();
                let bullet = plain.chars().skip(lead).take(2).collect::<String>() == "• ";
                (0, lead + if bullet { 2 } else { 0 })
            };
            super::wrap_line(line, width, keep, hang)
        })
        .collect()
}

impl Default for ConversationPane {
    fn default() -> Self {
        Self::new(Theme::default_dark())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{Message, MessageRole, ToolCall, ToolCallStatus, ToolResult};
    use std::sync::Arc;

    fn rows(lines: &[Line]) -> Vec<String> {
        lines
            .iter()
            .map(|l| {
                let text: String = l.spans.iter().map(|s| s.content.as_ref()).collect();
                text.trim_end().to_string()
            })
            .collect()
    }

    #[test]
    fn long_messages_wrap_under_the_chip_and_keep_styles() {
        let chip = Style::default().fg(ratatui::style::Color::Red);
        let line = Line::from(vec![
            Span::styled(" assistant ", chip),
            Span::raw(" "),
            Span::raw("one two three four five six seven"),
        ]);
        let wrapped = wrap_block(vec![line], 28, true);
        assert_eq!(
            rows(&wrapped),
            [
                " assistant  one two three",
                "            four five six",
                "            seven"
            ]
        );
        assert_eq!(wrapped[0].spans[0].style, chip);
        assert!(wrapped.iter().all(|l| l.width() <= 28));
    }

    #[test]
    fn rendered_long_message_wraps_inside_the_frame() {
        let mut pane = ConversationPane::new(Theme::default_dark());
        pane.handle_event(&Event::Message(Message {
            role: MessageRole::Assistant,
            content: "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda omega"
                .to_string(),
            tool_calls: None,
            tool_call_id: None,
            ts: 1,
            thinking: None,
            extras: Default::default(),
        }));
        let area = RRect::new(0, 0, 40, 8);
        let mut buf = Buffer::empty(area);
        pane.render(area, &mut buf);
        let text: String = (0..area.height)
            .flat_map(|y| (0..area.width).map(move |x| (x, y)))
            .map(|(x, y)| buf[(x, y)].symbol().to_string())
            .collect();
        assert!(text.contains("omega"), "the end of the message is cut off");
    }

    #[test]
    fn jump_to_latest_button_shows_when_scrolled_up_and_returns_to_the_end() {
        use crate::ui::components::test_util::click;
        let mut pane = ConversationPane::new(Theme::default_dark());
        for i in 0..30 {
            pane.handle_event(&Event::Message(Message {
                role: MessageRole::User,
                content: format!("message {i}"),
                tool_calls: None,
                tool_call_id: None,
                ts: i,
                thinking: None,
                extras: Default::default(),
            }));
        }
        let area = RRect::new(0, 0, 60, 10);
        pane.render(area, &mut Buffer::empty(area));
        assert_eq!(pane.jump_hit, RRect::default(), "at the end: no button");

        for _ in 0..12 {
            pane.scroll_up();
        }
        let mut buf = Buffer::empty(area);
        pane.render(area, &mut buf);
        let hit = pane.jump_hit;
        assert_ne!(hit, RRect::default(), "scrolled up: button shown");
        let row: String = (hit.x..hit.x + hit.width)
            .map(|x| buf[(x, hit.y)].symbol().to_string())
            .collect();
        assert!(row.contains("Jump to latest"));

        assert!(pane.handle_mouse(click(hit.x + 2, hit.y)));
        assert!(pane.auto_scroll);
        pane.render(area, &mut Buffer::empty(area));
        assert_eq!(pane.selected(), Some(29));
        assert_eq!(pane.jump_hit, RRect::default());
    }

    #[test]
    fn overlong_words_are_split_and_list_indent_is_kept() {
        let wrapped = wrap_block(vec![Line::from("  • abcdefghijklmnop")], 10, false);
        assert_eq!(rows(&wrapped), ["  • abcdef", "    ghijkl", "    mnop"]);
    }

    fn test_theme() -> Arc<Theme> {
        Theme::default_dark()
    }

    #[test]
    fn test_conversation_pane_new() {
        let pane = ConversationPane::new(test_theme());
        assert!(pane.is_empty());
        assert_eq!(pane.len(), 0);
    }

    #[test]
    fn test_add_user_message() {
        let mut pane = ConversationPane::new(test_theme());
        let msg = Message {
            role: MessageRole::User,
            content: "Hello".to_string(),
            tool_calls: None,
            tool_call_id: None,
            ts: 1,
            thinking: None,
            extras: Default::default(),
        };
        pane.handle_event(&crate::events::Event::Message(msg));
        assert_eq!(pane.len(), 1);
    }

    #[test]
    fn test_add_assistant_message() {
        let mut pane = ConversationPane::new(test_theme());
        let msg = Message {
            role: MessageRole::Assistant,
            content: "Hi there".to_string(),
            tool_calls: None,
            tool_call_id: None,
            ts: 1,
            thinking: None,
            extras: Default::default(),
        };
        pane.handle_event(&crate::events::Event::Message(msg));
        assert_eq!(pane.len(), 1);
    }

    #[test]
    fn test_streaming_tokens() {
        let mut pane = ConversationPane::new(test_theme());
        let msg = Message {
            role: MessageRole::Assistant,
            content: "Hello".to_string(),
            tool_calls: None,
            tool_call_id: None,
            ts: 1,
            thinking: None,
            extras: Default::default(),
        };
        pane.handle_event(&crate::events::Event::Message(msg));
        pane.handle_event(&crate::events::Event::Token(crate::events::Token {
            delta: " world".to_string(),
            ts: 2,
        }));
        assert!(
            pane.messages
                .back()
                .unwrap()
                .message
                .content
                .contains("world")
        );
        assert!(pane.messages.back().unwrap().is_streaming);
    }

    #[test]
    fn test_tool_call_and_result() {
        let mut pane = ConversationPane::new(test_theme());
        let msg = Message {
            role: MessageRole::Assistant,
            content: "Let me run a tool".to_string(),
            tool_calls: None,
            tool_call_id: None,
            ts: 1,
            thinking: None,
            extras: Default::default(),
        };
        pane.handle_event(&crate::events::Event::Message(msg));

        let call = ToolCall {
            id: "call-1".to_string(),
            name: "read".to_string(),
            args: serde_json::json!({"path": "test.txt"}),
            status: ToolCallStatus::Pending,
        };
        pane.handle_event(&crate::events::Event::ToolCall(call));

        let result = ToolResult {
            id: "call-1".to_string(),
            name: "read".to_string(),
            args: serde_json::json!({"path": "test.txt"}),
            output: "file content".to_string(),
            ok: true,
            duration_ms: 100,
            truncated: false,
            exit_code: None,
            timed_out: false,
            cancelled: false,
            images: Vec::new(),
        };
        pane.handle_event(&crate::events::Event::ToolResult(result));

        let last = pane.messages.back().unwrap();
        assert_eq!(last.tool_calls.len(), 1);
        assert_eq!(last.tool_results.len(), 1);
    }

    #[test]
    fn test_scroll() {
        let mut pane = ConversationPane::new(test_theme());
        for i in 0..10 {
            pane.handle_event(&crate::events::Event::Message(Message {
                role: MessageRole::User,
                content: format!("Msg {}", i),
                tool_calls: None,
                tool_call_id: None,
                ts: i as u64,
                thinking: None,
                extras: Default::default(),
            }));
        }
        pane.scroll_to_bottom();
        assert_eq!(pane.selected(), Some(9));
        pane.scroll_up();
        assert_eq!(pane.selected(), Some(8));
        pane.scroll_down();
        assert_eq!(pane.selected(), Some(9));
    }

    #[test]
    fn test_mouse_click_expands_tool_call_header_only() {
        use crate::ui::components::test_util::click;
        let mut pane = ConversationPane::new(test_theme());
        pane.handle_event(&crate::events::Event::Message(Message {
            role: MessageRole::Assistant,
            content: "Let me run a tool".to_string(),
            tool_calls: None,
            tool_call_id: None,
            ts: 1,
            thinking: None,
            extras: Default::default(),
        }));
        pane.handle_event(&crate::events::Event::ToolCall(ToolCall {
            id: "call-1".to_string(),
            name: "read".to_string(),
            args: serde_json::json!({"path": "test.txt"}),
            status: ToolCallStatus::Pending,
        }));
        let area = RRect::new(0, 0, 80, 20);
        pane.render(area, &mut Buffer::empty(area));

        // Message content occupies the first row(s); the header is recorded per message.
        let (header_line, _, _) = pane.headers[0][0];
        let first_row = 1;
        pane.handle_mouse(click(10, first_row));
        assert!(!pane.messages[0].tool_calls[0].expanded);
        assert!(!pane.auto_scroll);

        pane.handle_mouse(click(10, first_row + header_line as u16));
        assert!(pane.messages[0].tool_calls[0].expanded);
    }

    #[test]
    fn test_mouse_wheel_down_to_end_resumes_autoscroll() {
        use crate::ui::components::test_util::mouse;
        use crossterm::event::MouseEventKind;
        let mut pane = ConversationPane::new(test_theme());
        for i in 0..5 {
            pane.handle_event(&crate::events::Event::Message(Message {
                role: MessageRole::User,
                content: format!("Msg {}", i),
                tool_calls: None,
                tool_call_id: None,
                ts: i as u64,
                thinking: None,
                extras: Default::default(),
            }));
        }
        let area = RRect::new(0, 0, 80, 20);
        pane.render(area, &mut Buffer::empty(area));

        pane.handle_mouse(mouse(MouseEventKind::ScrollUp, 10, 5));
        assert!(!pane.auto_scroll);
        pane.handle_mouse(mouse(MouseEventKind::ScrollDown, 10, 5));
        assert!(!pane.auto_scroll);
        // Scrolling past the newest message resumes autoscroll.
        pane.handle_mouse(mouse(MouseEventKind::ScrollDown, 10, 5));
        assert!(pane.auto_scroll);
    }

    #[test]
    fn test_auto_scroll_disabled_on_scroll_up() {
        let mut pane = ConversationPane::new(test_theme());
        for i in 0..5 {
            pane.handle_event(&crate::events::Event::Message(Message {
                role: MessageRole::User,
                content: format!("Msg {}", i),
                tool_calls: None,
                tool_call_id: None,
                ts: i as u64,
                thinking: None,
                extras: Default::default(),
            }));
        }
        pane.scroll_to_bottom();
        assert!(pane.auto_scroll);
        pane.scroll_up();
        assert!(!pane.auto_scroll);
    }

    mod diffs {
        use super::*;
        use crate::events::{ChangeKind, DiffEvent};
        use crate::tool::diff::{FileChange, Snapshot};
        use crate::ui::components::test_util::click;

        fn diff_of(old: &str, new: &str) -> FileDiff {
            FileChange::new(
                "src/lib.rs",
                Snapshot::Text(old.to_string()),
                Snapshot::Text(new.to_string()),
            )
            .to_diff()
        }

        /// A pane with one assistant message and an `edit` call carrying `diff`.
        fn pane_with(diff: FileDiff, diff_first: bool) -> ConversationPane {
            let mut pane = ConversationPane::new(Theme::default_dark());
            pane.handle_event(&Event::Message(Message {
                role: MessageRole::Assistant,
                content: "Editing".to_string(),
                tool_calls: None,
                tool_call_id: None,
                ts: 1,
                thinking: None,
                extras: Default::default(),
            }));
            let event = Event::Diff(DiffEvent {
                id: "e1".to_string(),
                diff,
            });
            if diff_first {
                pane.handle_event(&event);
            }
            pane.handle_event(&Event::ToolCall(ToolCall {
                id: "e1".to_string(),
                name: "edit".to_string(),
                args: serde_json::json!({"path": "src/lib.rs"}),
                status: ToolCallStatus::Pending,
            }));
            if !diff_first {
                pane.handle_event(&event);
            }
            pane
        }

        fn screen(pane: &mut ConversationPane, w: u16, h: u16) -> Vec<String> {
            let area = RRect::new(0, 0, w, h);
            let mut buf = Buffer::empty(area);
            pane.render(area, &mut buf);
            (0..h)
                .map(|y| {
                    (0..w)
                        .map(|x| buf[(x, y)].symbol().to_string())
                        .collect::<String>()
                        .trim_end()
                        .to_string()
                })
                .collect()
        }

        fn screen_text(pane: &mut ConversationPane, w: u16, h: u16) -> String {
            screen(pane, w, h).join("\n")
        }

        #[test]
        fn collapsed_row_shows_path_and_counts_at_both_sizes() {
            for (w, h) in [(80, 24), (120, 40)] {
                for diff_first in [true, false] {
                    let mut pane = pane_with(diff_of("a\nb\n", "a\nc\nd\n"), diff_first);
                    let text = screen_text(&mut pane, w, h);
                    assert!(text.contains("▶ ⟳ edit src/lib.rs +2 −1 (e1)"), "{text}");
                    assert!(!text.contains("@@"), "collapsed rows hide the hunks");
                }
            }
        }

        #[test]
        fn expanded_shows_numbered_hunks_with_prefixes_instead_of_json() {
            for (w, h) in [(80, 24), (120, 40)] {
                let mut pane = pane_with(diff_of("a\nb\nc\n", "a\nB\nc\n"), true);
                pane.toggle_expand(0, true, 0);
                let text = screen_text(&mut pane, w, h);
                for expected in ["@@ -1,3 +1,3 @@", " 2 - b", " 2 + B", " 3   c"] {
                    assert!(text.contains(expected), "{expected:?} missing:\n{text}");
                }
                assert!(!text.contains("\"path\""), "arguments replaced by the diff");
            }
        }

        #[test]
        fn long_lines_wrap_inside_the_frame_with_a_hanging_indent() {
            let long = "word ".repeat(40);
            let mut pane = pane_with(diff_of("x\n", &format!("{long}\n")), true);
            pane.toggle_expand(0, true, 0);
            let rows = screen(&mut pane, 80, 24);
            let start = rows.iter().position(|r| r.contains("+ word")).unwrap();
            let col = |row: &str| row.find("word").map(|i| row[..i].chars().count());
            assert_eq!(col(&rows[start]), col(&rows[start + 1]), "{rows:?}");
            assert!(rows.iter().all(|r| r.chars().count() <= 80));
        }

        #[test]
        fn preflight_failure_is_an_error_row() {
            let failed = FileChange::failed("src/lib.rs", ChangeKind::Modify, "old_str not found");
            let mut pane = pane_with(failed.to_diff(), true);
            let text = screen_text(&mut pane, 100, 20);
            assert!(text.contains("✗ preview failed"));
            pane.toggle_expand(0, true, 0);
            let text = screen_text(&mut pane, 100, 20);
            assert!(
                text.contains("✗ preview failed: old_str not found"),
                "{text}"
            );
        }

        #[test]
        fn long_diffs_are_capped_and_the_more_row_expands_on_click() {
            let new: String = (0..100).map(|i| format!("line {i}\n")).collect();
            let mut pane = pane_with(diff_of("", &new), true);
            pane.toggle_expand(0, true, 0);
            let mut rows = screen(&mut pane, 100, 80);
            assert!(rows.iter().any(|r| r.contains("line 38")));
            assert!(!rows.iter().any(|r| r.contains("line 60")));
            let more = rows
                .iter()
                .position(|r| r.contains("… 61 more lines"))
                .unwrap();

            assert!(pane.handle_mouse(click(10, more as u16)));
            rows = screen(&mut pane, 100, 120);
            assert!(rows.iter().any(|r| r.contains("line 99")));
            assert!(!rows.iter().any(|r| r.contains("more lines")));
        }

        #[test]
        fn enter_expands_then_shows_all_then_collapses() {
            let new: String = (0..100).map(|i| format!("line {i}\n")).collect();
            let mut pane = pane_with(diff_of("", &new), true);
            pane.scroll_to_bottom();
            pane.render(
                RRect::new(0, 0, 100, 80),
                &mut Buffer::empty(RRect::new(0, 0, 100, 80)),
            );

            pane.toggle_selected();
            assert!(pane.messages[0].tool_calls[0].expanded);
            assert!(!pane.messages[0].tool_calls[0].show_all);
            pane.toggle_selected();
            assert!(pane.messages[0].tool_calls[0].show_all);
            pane.toggle_selected();
            assert!(!pane.messages[0].tool_calls[0].expanded);
            assert!(!pane.messages[0].tool_calls[0].show_all);
        }
    }

    mod thinking {
        use super::*;
        use crate::events::{ModelCall, Thinking};
        use crate::ui::components::test_util::click;

        const REASONING: &str = "first compare the two options then pick the cheaper one";

        fn think(pane: &mut ConversationPane, delta: &str) {
            pane.handle_event(&Event::Thinking(Thinking {
                content: delta.to_string(),
                ts: 1,
            }));
        }

        fn answer(thinking: Option<&str>, content: &str) -> Message {
            Message {
                role: MessageRole::Assistant,
                content: content.to_string(),
                tool_calls: None,
                tool_call_id: None,
                ts: 2,
                thinking: thinking.map(str::to_string),
                extras: Default::default(),
            }
        }

        /// A finished model call: streamed thinking, then the final message.
        fn pane_with(mode: ShowThinking, content: &str) -> ConversationPane {
            let mut pane = ConversationPane::new(Theme::default_dark());
            pane.set_show_thinking(mode);
            think(&mut pane, "first compare the two options ");
            think(&mut pane, "then pick the cheaper one");
            pane.handle_event(&Event::Message(answer(Some(REASONING), content)));
            pane
        }

        fn screen(pane: &mut ConversationPane, w: u16, h: u16) -> Vec<String> {
            let area = RRect::new(0, 0, w, h);
            let mut buf = Buffer::empty(area);
            pane.render(area, &mut buf);
            (0..h)
                .map(|y| {
                    (0..w)
                        .map(|x| buf[(x, y)].symbol().to_string())
                        .collect::<String>()
                        .trim_end()
                        .to_string()
                })
                .collect()
        }

        fn text(pane: &mut ConversationPane, w: u16, h: u16) -> String {
            screen(pane, w, h).join("\n")
        }

        #[test]
        fn collapsed_is_one_row_above_the_answer() {
            for (w, h) in [(80, 24), (120, 40)] {
                let mut pane = pane_with(ShowThinking::Collapsed, "Use the cheaper one.");
                let rows = screen(&mut pane, w, h);
                let head = rows
                    .iter()
                    .position(|r| r.contains("assistant"))
                    .expect("chip row");
                assert!(rows[head].contains("▶ thinking · 10 words"), "{rows:?}");
                assert!(rows[head + 1].contains("Use the cheaper one."), "{rows:?}");
                assert!(!rows.join("\n").contains("compare"));
            }
        }

        #[test]
        fn thinking_streams_live_then_the_message_replaces_it() {
            let mut pane = ConversationPane::new(Theme::default_dark());
            think(&mut pane, "first compare ");
            assert_eq!(pane.len(), 1);
            assert!(text(&mut pane, 80, 10).contains("▶ thinking… · 2 words"));

            // Tokens stream into the same row, which stops being live.
            pane.handle_event(&Event::Token(crate::events::Token {
                delta: "Use".to_string(),
                ts: 2,
            }));
            let shown = text(&mut pane, 80, 10);
            assert!(shown.contains("▶ thinking · 2 words") && shown.contains("Use"));

            pane.handle_event(&Event::Message(answer(Some("first compare "), "Use it")));
            assert_eq!(pane.len(), 1, "the final message replaces the live block");
            assert!(!pane.messages[0].thinking_pending);
            assert_eq!(pane.messages[0].message.content, "Use it");
        }

        #[test]
        fn expanded_mode_opens_by_default_and_wraps_with_a_hanging_indent() {
            let long = "reason ".repeat(30);
            let mut pane = ConversationPane::new(Theme::default_dark());
            pane.set_show_thinking(ShowThinking::Expanded);
            pane.handle_event(&Event::Message(answer(Some(&long), "Done.")));
            for (w, h) in [(80, 24), (120, 40)] {
                let rows = screen(&mut pane, w, h);
                assert!(rows.iter().any(|r| r.contains("▼ thinking · 30 words")));
                assert!(rows.iter().all(|r| r.chars().count() <= w as usize));
                let body: Vec<_> = rows.iter().filter(|r| r.contains("reason")).collect();
                assert!(body.len() > 1, "long thinking wraps");
                let col = |r: &str| r[..r.find("reason").unwrap()].chars().count();
                assert!(body.iter().all(|r| col(r) == col(body[0])), "{body:?}");
                assert!(rows.iter().any(|r| r.contains("Done.")));
            }
        }

        #[test]
        fn hidden_mode_renders_nothing_and_builds_no_block() {
            let mut pane = pane_with(ShowThinking::Hidden, "Use the cheaper one.");
            assert_eq!(pane.len(), 1);
            let shown = text(&mut pane, 80, 10);
            assert!(!shown.contains("thinking") && !shown.contains("compare"));
            assert!(shown.contains("assistant") && shown.contains("Use the cheaper one."));
            pane.toggle_selected();
            assert_eq!(pane.messages[0].thinking_open, None);
        }

        #[test]
        fn enter_and_click_toggle_the_block() {
            let mut pane = pane_with(ShowThinking::Collapsed, "Use the cheaper one.");
            pane.scroll_to_bottom();
            assert!(!text(&mut pane, 80, 24).contains("compare"));

            pane.toggle_selected();
            let rows = screen(&mut pane, 80, 24);
            assert!(rows.iter().any(|r| r.contains("▼ thinking")));
            assert!(rows.iter().any(|r| r.contains("compare the two options")));
            pane.toggle_selected();
            assert!(!text(&mut pane, 80, 24).contains("compare"));

            let head = screen(&mut pane, 80, 24)
                .iter()
                .position(|r| r.contains("▶ thinking"))
                .unwrap();
            assert!(pane.handle_mouse(click(10, head as u16)));
            assert!(text(&mut pane, 80, 24).contains("compare the two options"));
            let head = screen(&mut pane, 80, 24)
                .iter()
                .position(|r| r.contains("▼ thinking"))
                .unwrap();
            assert!(pane.handle_mouse(click(10, head as u16)));
            assert!(!text(&mut pane, 80, 24).contains("compare"));
        }

        #[test]
        fn enter_opens_thinking_before_the_tool_calls() {
            let mut pane = pane_with(ShowThinking::Collapsed, "Running it.");
            pane.handle_event(&Event::ToolCall(ToolCall {
                id: "t1".to_string(),
                name: "read".to_string(),
                args: serde_json::json!({"path": "a"}),
                status: ToolCallStatus::Pending,
            }));
            pane.scroll_to_bottom();
            pane.toggle_selected();
            assert!(pane.messages[0].thinking_open == Some(true));
            assert!(!pane.messages[0].tool_calls[0].expanded);
            pane.toggle_selected();
            assert!(pane.messages[0].tool_calls[0].expanded);
            pane.toggle_selected();
            assert!(!pane.messages[0].tool_calls[0].expanded);
            assert_eq!(pane.messages[0].thinking_open, Some(false));
        }

        #[test]
        fn thinking_is_not_visible_output() {
            let pane = pane_with(ShowThinking::Expanded, "Use the cheaper one.");
            assert_eq!(pane.messages[0].message.content, "Use the cheaper one.");
            assert_eq!(
                pane.messages[0].message.thinking.as_deref(),
                Some(REASONING)
            );
            // A message with only thinking shows the block and no empty answer row.
            let mut only = ConversationPane::new(Theme::default_dark());
            only.handle_event(&Event::Message(answer(Some("hm"), "")));
            let rows = screen(&mut only, 60, 8);
            assert!(
                rows.iter()
                    .any(|r| r.contains("assistant") && r.contains("▶ thinking"))
            );
        }

        #[test]
        fn a_retried_attempt_drops_its_partial_block() {
            let mut pane = ConversationPane::new(Theme::default_dark());
            think(&mut pane, "half a thought");
            pane.handle_event(&Event::ModelCall(ModelCall {
                iteration: 1,
                attempt: 1,
                model: "m".to_string(),
                ttft_ms: None,
                total_ms: 5,
                usage: None,
                usage_estimated: false,
                cost_usd: None,
                stop_reason: None,
                error: Some("stream interrupted".to_string()),
                retried: true,
                retry_limit: Some(3),
                ts: 1,
            }));
            // Only the retry notice is left; the partial block is gone.
            assert!(pane.messages.iter().all(|m| m.notice.is_some()));
        }

        #[test]
        fn an_interrupted_turn_keeps_the_block_but_stops_it_being_live() {
            let mut pane = ConversationPane::new(Theme::default_dark());
            think(&mut pane, "half a thought");
            pane.handle_event(&Event::Interrupted(crate::events::Interrupted {
                user_initiated: true,
            }));
            let shown = text(&mut pane, 60, 8);
            assert!(shown.contains("▶ thinking · 3 words"), "{shown}");
        }

        #[test]
        fn long_thinking_keeps_its_newest_rows() {
            let body: String = (0..100).map(|i| format!("step {i}\n")).collect();
            let mut pane = ConversationPane::new(Theme::default_dark());
            pane.set_show_thinking(ShowThinking::Expanded);
            pane.handle_event(&Event::Message(answer(Some(&body), "Done.")));
            let shown = text(&mut pane, 80, 80);
            assert!(shown.contains("… 60 earlier lines"), "{shown}");
            assert!(shown.contains("step 99") && !shown.contains("step 10\n"));
            assert!(shown.contains("Done."), "the answer is never cut off");
        }

        #[test]
        fn resumed_history_rebuilds_blocks_from_message_thinking() {
            let history = [
                Message {
                    role: MessageRole::User,
                    ..answer(None, "Which one?")
                },
                answer(Some(REASONING), "The cheaper one."),
                Message {
                    role: MessageRole::Tool,
                    tool_call_id: Some("t".to_string()),
                    ..answer(None, "tool output")
                },
                answer(None, ""),
            ];
            for (mode, expect) in [
                (ShowThinking::Collapsed, "▶ thinking · 10 words"),
                (ShowThinking::Expanded, "compare the two options"),
            ] {
                let mut pane = ConversationPane::new(Theme::default_dark());
                pane.set_show_thinking(mode);
                pane.load_history(&history);
                assert_eq!(pane.len(), 2, "only user and assistant text with content");
                let shown = text(&mut pane, 80, 24);
                assert!(shown.contains(expect), "{shown}");
                assert!(shown.contains("The cheaper one."));
            }
            let mut hidden = ConversationPane::new(Theme::default_dark());
            hidden.set_show_thinking(ShowThinking::Hidden);
            hidden.load_history(&history);
            assert!(!text(&mut hidden, 80, 24).contains("thinking"));
        }
    }

    mod notices {
        use super::*;
        use crate::events::{
            CompactionTrigger, ErrorEvent, Interrupted, ModelCall, SubAgentComplete, SubAgentError,
        };

        fn screen(pane: &mut ConversationPane, w: u16, h: u16) -> Vec<String> {
            let area = RRect::new(0, 0, w, h);
            let mut buf = Buffer::empty(area);
            pane.render(area, &mut buf);
            (0..h)
                .map(|y| {
                    (0..w)
                        .map(|x| buf[(x, y)].symbol().to_string())
                        .collect::<String>()
                        .trim_end()
                        .to_string()
                })
                .collect()
        }

        fn text(pane: &mut ConversationPane, w: u16, h: u16) -> String {
            screen(pane, w, h).join("\n")
        }

        fn error(code: &str, message: &str) -> Event {
            Event::Error(ErrorEvent {
                code: code.to_string(),
                message: message.to_string(),
            })
        }

        fn failed_call(attempt: usize, retry_limit: Option<usize>, reason: &str) -> Event {
            Event::ModelCall(ModelCall {
                iteration: 0,
                attempt,
                model: "m".to_string(),
                ttft_ms: None,
                total_ms: 5,
                usage: None,
                usage_estimated: false,
                cost_usd: None,
                stop_reason: None,
                error: Some(reason.to_string()),
                retried: true,
                retry_limit,
                ts: 1,
            })
        }

        fn compaction(strategy: CompactionStrategy, before: usize, after: usize) -> Event {
            Event::Compaction(CompactionEvent {
                trigger: CompactionTrigger::Auto,
                strategy,
                tokens_before: before,
                tokens_after: after,
                messages_removed: 12,
                turns_summarized: 3,
                native_provider: None,
                summary: String::new(),
                ts: 1,
            })
        }

        fn tool_result(id: &str) -> ToolResult {
            ToolResult {
                id: id.to_string(),
                name: "read".to_string(),
                args: serde_json::json!({}),
                output: "ok".to_string(),
                ok: true,
                duration_ms: 1,
                truncated: false,
                exit_code: None,
                timed_out: false,
                cancelled: false,
                images: Vec::new(),
            }
        }

        fn only_notice(event: Event) -> (NoticeKind, String) {
            let mut pane = ConversationPane::new(Theme::default_dark());
            pane.handle_event(&event);
            assert_eq!(pane.len(), 1);
            let notice = pane.messages[0].notice.clone().expect("a notice");
            (notice.kind, notice.text)
        }

        #[test]
        fn an_error_shows_its_code_and_message_without_cutting_it() {
            let long = "estimated 9000 tokens > cap 8000 tokens ".repeat(4);
            let mut pane = ConversationPane::new(Theme::default_dark());
            pane.handle_event(&error("context_cap_exceeded", &long));
            let rows = screen(&mut pane, 50, 12);
            let shown = rows.join("\n");
            assert!(
                shown.contains("✗ context_cap_exceeded — estimated 9000"),
                "{shown}"
            );
            // Wrapped rows hang under the glyph, and the whole message is there.
            assert_eq!(shown.matches("tokens").count(), 8, "{shown}");
            assert!(rows.iter().all(|r| r.chars().count() <= 50));
        }

        #[test]
        fn a_context_warning_reports_the_percentage_as_an_estimate() {
            let (kind, text) = only_notice(Event::ContextWarning(ContextWarning {
                level: ContextWarningLevel::Warning,
                used_tokens: 7_000,
                max_tokens: 8_000,
                ts: 1,
            }));
            assert_eq!(kind, NoticeKind::ContextWarning);
            assert_eq!(
                text,
                "Context nearly full: 87% (about 7.0k of 8.0k tokens, estimated) · /compact frees space"
            );
            let (_, critical) = only_notice(Event::ContextWarning(ContextWarning {
                level: ContextWarningLevel::Critical,
                used_tokens: 7_700,
                max_tokens: 8_000,
                ts: 1,
            }));
            assert!(
                critical.starts_with("Context almost out: 96%"),
                "{critical}"
            );
        }

        #[test]
        fn consecutive_retries_update_one_row() {
            let mut pane = ConversationPane::new(Theme::default_dark());
            pane.handle_event(&failed_call(0, Some(3), "429 rate limited"));
            assert_eq!(
                pane.messages[0].notice.as_ref().unwrap().text,
                "Retry 1/3: 429 rate limited"
            );
            pane.handle_event(&failed_call(1, Some(3), "429 rate limited"));
            pane.handle_event(&failed_call(2, Some(3), "503 overloaded"));
            assert_eq!(pane.len(), 1);
            let shown = text(&mut pane, 80, 6);
            assert!(shown.contains("⟳ Retry 3/3: 503 overloaded"), "{shown}");

            // A later, separate call gets its own row.
            pane.handle_event(&Event::Message(Message {
                role: MessageRole::Assistant,
                content: "done".to_string(),
                tool_calls: None,
                tool_call_id: None,
                ts: 2,
                thinking: None,
                extras: Default::default(),
            }));
            pane.handle_event(&failed_call(0, Some(3), "timeout"));
            assert_eq!(pane.len(), 3);
        }

        #[test]
        fn a_context_overflow_retry_has_no_count_and_long_reasons_are_cut_visibly() {
            let (kind, text) = only_notice(failed_call(0, None, "context length exceeded"));
            assert_eq!(
                (kind, text.as_str()),
                (NoticeKind::Retry, "Retrying: context length exceeded")
            );
            let (_, long) = only_notice(failed_call(0, Some(3), &"x ".repeat(300)));
            assert!(long.ends_with('…'), "{long}");
            assert!(long.chars().count() < 200);
        }

        #[test]
        fn an_interruption_shows_once_even_when_reported_twice() {
            let mut pane = ConversationPane::new(Theme::default_dark());
            for user_initiated in [false, true] {
                pane.handle_event(&Event::Interrupted(Interrupted { user_initiated }));
            }
            assert_eq!(pane.len(), 1);
            assert!(text(&mut pane, 60, 5).contains("■ Turn cancelled"));
        }

        #[test]
        fn compaction_shows_before_and_after_tokens_as_an_estimate() {
            let (kind, text) = only_notice(compaction(CompactionStrategy::Agentic, 82_300, 14_000));
            assert_eq!(kind, NoticeKind::Compaction);
            assert_eq!(
                text,
                "Compacted 82k → 14k tokens (12 messages summarized, estimated)"
            );
            let (_, pruned) = only_notice(compaction(CompactionStrategy::Prune, 900, 8_200));
            assert_eq!(
                pruned,
                "Pruned old tool output 900 → 8.2k tokens (estimated)"
            );
            let mut pane = ConversationPane::new(Theme::default_dark());
            pane.handle_event(&compaction(CompactionStrategy::Basic, 82_000, 14_000));
            assert!(text_of(&mut pane).contains("⇄ Compacted 82k → 14k"));
        }

        fn text_of(pane: &mut ConversationPane) -> String {
            text(pane, 100, 5)
        }

        #[test]
        fn sub_agent_outcomes_point_to_the_fleet_view() {
            let complete = |ok: bool| {
                Event::SubAgentComplete(SubAgentComplete {
                    subagent_id: "sa-1".to_string(),
                    todo_id: "t".to_string(),
                    summary: "Sub-agent 'sa-1' completed".to_string(),
                    tokens_used: 10,
                    result: ToolResult {
                        ok,
                        ..tool_result("r")
                    },
                    ts: 1,
                })
            };
            let (kind, text) = only_notice(complete(true));
            assert_eq!(kind, NoticeKind::SubAgentDone);
            assert_eq!(text, "Sub-agent 'sa-1' completed · see FleetView");
            assert_eq!(only_notice(complete(false)).0, NoticeKind::SubAgentStopped);

            let (kind, text) = only_notice(Event::SubAgentError(SubAgentError {
                subagent_id: "sa-2".to_string(),
                code: "execution_failed".to_string(),
                message: "model error".to_string(),
                ts: 1,
            }));
            assert_eq!(kind, NoticeKind::SubAgentFailed);
            assert_eq!(
                text,
                "Sub-agent 'sa-2' failed (execution_failed): model error · see FleetView"
            );
        }

        #[test]
        fn a_notice_between_a_tool_call_and_its_result_does_not_orphan_the_result() {
            let mut pane = ConversationPane::new(Theme::default_dark());
            pane.handle_event(&Event::Message(Message {
                role: MessageRole::Assistant,
                content: "reading".to_string(),
                tool_calls: None,
                tool_call_id: None,
                ts: 1,
                thinking: None,
                extras: Default::default(),
            }));
            pane.handle_event(&Event::ToolCall(ToolCall {
                id: "c1".to_string(),
                name: "read".to_string(),
                args: serde_json::json!({}),
                status: ToolCallStatus::Pending,
            }));
            pane.handle_event(&Event::SubAgentError(SubAgentError {
                subagent_id: "sa".to_string(),
                code: "aborted".to_string(),
                message: "stopped".to_string(),
                ts: 1,
            }));
            pane.handle_event(&Event::ToolResult(tool_result("c1")));
            assert_eq!(pane.len(), 2);
            assert_eq!(pane.messages[0].tool_results.len(), 1);
        }

        #[test]
        fn control_characters_and_line_breaks_are_flattened() {
            let (_, text) = only_notice(error("tool_error", "bad\u{1b}[31m\ninput\t\there"));
            assert_eq!(text, "tool_error — bad·[31m input here");
        }

        #[test]
        fn a_resumed_session_rebuilds_notices_in_place() {
            let user = Message {
                role: MessageRole::User,
                content: "go".to_string(),
                tool_calls: None,
                tool_call_id: None,
                ts: 1,
                thinking: None,
                extras: Default::default(),
            };
            let events = [
                Event::Message(user),
                failed_call(0, Some(3), "429"),
                Event::Token(crate::events::Token {
                    delta: "ignored".to_string(),
                    ts: 1,
                }),
                compaction(CompactionStrategy::Agentic, 9_000, 2_000),
                error("model_error", "provider down"),
                Event::Interrupted(Interrupted {
                    user_initiated: false,
                }),
                Event::Interrupted(Interrupted {
                    user_initiated: true,
                }),
            ];
            let mut pane = ConversationPane::new(Theme::default_dark());
            pane.load_events(&events);
            assert_eq!(pane.len(), 5);
            let shown = text(&mut pane, 80, 12);
            let at = |needle: &str| {
                shown
                    .find(needle)
                    .unwrap_or_else(|| panic!("{needle}: {shown}"))
            };
            assert!(at("user") < at("⟳ Retry 1/3") && at("⟳ Retry 1/3") < at("⇄ Compacted"));
            assert!(
                at("⇄ Compacted") < at("✗ model_error")
                    && at("✗ model_error") < at("■ Turn cancelled")
            );
        }

        fn question(id: &str, text: &str) -> Event {
            Event::Question(crate::events::Question {
                id: id.to_string(),
                question: text.to_string(),
                options: Vec::new(),
                allow_free_text: true,
            })
        }

        #[test]
        fn a_question_collapses_to_one_row_once_answered_at_both_sizes() {
            let mut pane = ConversationPane::new(Theme::default_dark());
            pane.handle_event(&question("q1", "Which database?"));
            assert!(pane.is_empty(), "nothing until the question is resolved");

            pane.handle_event(&Event::Answer(Answer::choice("q1", 1, "Postgres")));
            for (w, h) in [(80, 24), (120, 40)] {
                let shown = text(&mut pane, w, h);
                assert!(
                    shown.contains("? asked: Which database? → Postgres"),
                    "{w}x{h}:\n{shown}"
                );
            }
        }

        #[test]
        fn dismissed_and_unanswerable_questions_say_so() {
            let mut pane = ConversationPane::new(Theme::default_dark());
            pane.handle_event(&question("q1", "Port?"));
            pane.handle_event(&Event::Answer(Answer::cancelled("q1")));
            pane.handle_event(&question("q2", "Name?"));
            pane.handle_event(&Event::Answer(Answer::unavailable("q2")));
            let shown = text(&mut pane, 80, 24);
            assert!(shown.contains("asked: Port? → (cancelled)"), "{shown}");
            assert!(
                shown.contains("asked: Name? → (no user available)"),
                "{shown}"
            );

            // An answer to a question this pane never saw is ignored.
            pane.handle_event(&Event::Answer(Answer::text("zzz", "late")));
            assert_eq!(pane.len(), 2);
        }

        #[test]
        fn a_resumed_session_rebuilds_questions_and_answers_in_place() {
            let events = [
                question("q1", "Which port?"),
                Event::Answer(Answer::text("q1", "8080")),
                error("model_error", "provider down"),
                // Asked but never answered (the session ended): nothing to show.
                question("q2", "Unanswered?"),
            ];
            let mut pane = ConversationPane::new(Theme::default_dark());
            pane.load_events(&events);
            assert_eq!(pane.len(), 2);
            let shown = text(&mut pane, 80, 12);
            assert!(shown.find("? asked: Which port? → 8080") < shown.find("✗ model_error"));
            assert!(!shown.contains("Unanswered"));
        }
    }
}
