//! Conversation pane component — vertical message list with streaming token render.
//!
//! Per tui-design.md §5.1, §5.2:
//! - User messages left-aligned with `user` chip
//! - One `assistant` header per response, with streaming token render
//! - Tool results indented under assistant turn, collapsed by default
//! - Newest message at bottom; autoscroll follows stream unless user scrolls up
//! - Typewriter cursor blink; typing indicator (three pulsing dots) while model thinking

use super::ListHits;
use super::diff_view;
use super::tool_summary;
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
    widgets::{Scrollbar, ScrollbarOrientation, ScrollbarState, StatefulWidget, Widget},
};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthChar;

/// Result of a mouse event sent to the conversation pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConversationMouse {
    /// Not for the conversation pane (outside it, and no drag in progress).
    Ignored,
    /// Consumed; nothing more to do.
    Handled,
    /// Right click with a selection: copy this text to the clipboard.
    Copy(String),
}

/// A position in the rendered conversation text: `(absolute_row, char_col)`.
type TextPos = (usize, usize);

/// Byte offset of char column `col` in `line` (end of line if past it).
fn byte_at(line: &str, col: usize) -> usize {
    line.char_indices().nth(col).map_or(line.len(), |(i, _)| i)
}

/// Char column in `line` corresponding to display column `target_x`.
fn char_col_at(line: &str, target_x: usize) -> usize {
    let mut x = 0usize;
    for (i, ch) in line.chars().enumerate() {
        let w = ch.width().unwrap_or(0);
        if x + w > target_x {
            return i;
        }
        x += w;
    }
    line.chars().count()
}

/// Display column width of the first `char_col` characters of `line`.
fn display_col_of(line: &str, char_col: usize) -> usize {
    line.chars()
        .take(char_col)
        .map(|ch| ch.width().unwrap_or(0))
        .sum()
}

/// Plain text of a rendered `Line`, with trailing spaces trimmed.
fn line_plain_text(line: &Line<'_>) -> String {
    let mut out = String::new();
    for span in &line.spans {
        out.push_str(span.content.as_ref());
    }
    let trimmed_len = out.trim_end().len();
    out.truncate(trimmed_len);
    out
}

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
const TYPING_FRAMES: &[&str] = super::SPINNER;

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

impl RenderedMessage {
    fn is_visible(&self, show_thinking: ShowThinking) -> bool {
        self.message.role != MessageRole::Assistant
            || self.is_streaming
            || !self.message.content.trim().is_empty()
            || !self.tool_calls.is_empty()
            || !self.tool_results.is_empty()
            || (show_thinking != ShowThinking::Hidden && thinking_text(self).is_some())
    }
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
    /// Consecutive activity calls within one message.
    Group,
    /// Activity group spanning one or more messages.
    CrossGroup,
    /// Thinking block belonging to a message in an activity group.
    CrossThinking(usize),
    /// Tool call header inside a cross-message group: carries `msg_idx`; `item` is `tc_idx`.
    CrossCall(usize),
    /// "… N more" row inside a cross-message group: carries `msg_idx`; `item` is `tc_idx`.
    CrossMoreRows(usize),
    /// Tool call header: expand or collapse it.
    Call,
    /// Tool result header: expand or collapse it.
    Result,
    /// "… N more" row under a diff: show every row.
    MoreRows,
}

/// Whether a rendered unit is a single message or a cross-message group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnitKind {
    /// A single message at the given index.
    Single(usize),
    /// A cross-message group at the given index in `cross_groups`.
    CrossGroup(usize),
}

/// `(line within the message, kind, index)` of a clickable tool call/result row.
type HeaderLine = (usize, HeaderKind, usize);

/// A rendered message item and its tool call/result header lines.
type MessageItem<'a> = (Vec<Line<'a>>, Vec<HeaderLine>);

/// Rows moved per wheel notch.
const WHEEL_ROWS: isize = 3;

/// Lines of a running tool's live output shown under its row.
const LIVE_TAIL_LINES: usize = 8;

/// Most live output kept per running tool call, in bytes (the newest).
const LIVE_OUTPUT_BYTES: usize = 16 * 1024;

/// Running tool calls whose live output is kept at once.
const MAX_LIVE_CALLS: usize = 32;

/// Characters of a tool call's summary shown on its row.
const SUMMARY_CHARS: usize = 120;

/// Characters of a failed call's first output line shown on its row.
const FAILURE_CHARS: usize = 100;

/// Conversation pane state.
#[derive(Debug)]
pub struct ConversationPane {
    messages: VecDeque<RenderedMessage>,
    /// Message that Enter acts on; marked in the gutter, not highlighted.
    selected: Option<usize>,
    hover: Option<(u16, u16)>,
    open_groups: std::collections::HashSet<String>,
    /// First visible row of the stacked messages, as of the last render.
    scroll: usize,
    /// Rows of all messages and rows on screen, as of the last render.
    total_rows: usize,
    view_rows: usize,
    /// Bring the selected message into view at the next render (keyboard navigation).
    reveal_selected: bool,
    hits: ListHits,
    /// The "Jump to latest" button from the last render (empty when not shown).
    jump_hit: RRect,
    /// The scrollbar column from the last render (empty when everything fits).
    scrollbar_hit: RRect,
    dragging_scrollbar: bool,
    /// Plain text of each rendered row from the last render, used for mouse text selection.
    rendered_rows: Vec<String>,
    /// The text column region (excluding gutter and scrollbar) from the last render.
    text_area: RRect,
    /// Active text selection as `(anchor, focus)` in `(rendered_row, char_col)`.
    text_selection: Option<(TextPos, TextPos)>,
    /// True while dragging a left-button text selection.
    dragging_selection: bool,
    /// Initial `Down(Left)` coordinates for a pending click (fires header toggle on `Up` if not dragged).
    pending_click: Option<(u16, u16)>,
    headers: Vec<Vec<HeaderLine>>,
    /// Diffs by tool call id that arrived before the call's row.
    pending_diffs: std::collections::HashMap<String, FileDiff>,
    /// Output so far of running tool calls, by call id.
    live_output: std::collections::HashMap<String, String>,
    /// Open questions by id, until their answer turns them into a notice.
    open_questions: std::collections::HashMap<String, String>,
    /// Prompts waiting for the running turn to end (M44), oldest first. Drawn after every
    /// message, so output that arrives meanwhile stays above them.
    queued: Vec<String>,
    /// Steering messages the running turn has not picked up yet (M45), oldest first. Drawn
    /// after every message and before the queued prompts.
    steering: Vec<String>,
    auto_scroll: bool,
    typing_indicator: bool,
    typing_frame: usize,
    spinner_frame: usize,
    last_typing_tick: Instant,
    /// Clock of the running-call spinner.
    created: Instant,
    theme: Arc<Theme>,
    reduced_motion: bool,
    show_thinking: ShowThinking,
    #[cfg(feature = "markdown")]
    render_mode: RenderMode,
    /// Activity groups found in the last render.
    cross_groups: Vec<CrossGroup>,
    /// The kind of each rendered unit (single message or cross-group), parallel to `headers`.
    unit_kinds: Vec<UnitKind>,
}

/// Collapsible activity families that share the Explored/Edited/Ran row UX.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActivityFamily {
    Explore,
    Edit,
    Run,
}

impl ActivityFamily {
    fn label(self) -> &'static str {
        match self {
            Self::Explore => "Explored",
            Self::Edit => "Edited",
            Self::Run => "Ran",
        }
    }

    fn kind_names(self) -> &'static [&'static str] {
        match self {
            Self::Explore => &["read", "grep", "glob"],
            Self::Edit => &["edit", "write", "delete"],
            Self::Run => &["run"],
        }
    }
}

/// A group of tool calls between assistant messages visible to the user.
#[derive(Debug, Clone)]
struct CrossGroup {
    /// Index of the first message in the group (in `self.messages`).
    start: usize,
    /// Index of the last message in the group (inclusive).
    end: usize,
    /// The tool call id of the first message's first call (used as the group id for open/close).
    group_id: String,
    /// One family when all calls belong to it; mixed groups use the Activity label.
    family: Option<ActivityFamily>,
    /// Per-tool counts in display order.
    counts: Vec<(String, usize)>,
    /// Number of failed calls in the group.
    failed: usize,
    /// Number of calls still running.
    pending: usize,
}

impl ConversationPane {
    pub fn new(theme: Arc<Theme>) -> Self {
        let reduced_motion = theme.reduced_motion.enabled;
        Self {
            messages: VecDeque::with_capacity(MAX_MESSAGES),
            selected: None,
            hover: None,
            open_groups: std::collections::HashSet::new(),
            scroll: 0,
            total_rows: 0,
            view_rows: 0,
            reveal_selected: false,
            hits: ListHits::default(),
            jump_hit: RRect::default(),
            scrollbar_hit: RRect::default(),
            dragging_scrollbar: false,
            rendered_rows: Vec::new(),
            text_area: RRect::default(),
            text_selection: None,
            dragging_selection: false,
            pending_click: None,
            headers: Vec::new(),
            pending_diffs: std::collections::HashMap::new(),
            live_output: std::collections::HashMap::new(),
            open_questions: std::collections::HashMap::new(),
            queued: Vec::new(),
            steering: Vec::new(),
            auto_scroll: true,
            typing_indicator: false,
            typing_frame: 0,
            spinner_frame: 0,
            last_typing_tick: Instant::now(),
            created: Instant::now(),
            theme,
            reduced_motion,
            show_thinking: ShowThinking::default(),
            #[cfg(feature = "markdown")]
            render_mode: RenderMode::Auto,
            cross_groups: Vec::new(),
            unit_kinds: Vec::new(),
        }
    }

    /// Empty the pane for another conversation (a restored session). Display settings
    /// (theme, thinking mode, markdown mode) stay.
    pub fn reset(&mut self) {
        let mut fresh = Self::new(self.theme.clone());
        fresh.reduced_motion = self.reduced_motion;
        fresh.show_thinking = self.show_thinking;
        #[cfg(feature = "markdown")]
        {
            fresh.render_mode = self.render_mode;
        }
        *self = fresh;
    }

    /// Show the prompts queued behind the running turn as muted `queued` rows at the end.
    pub fn set_queued(&mut self, prompts: Vec<String>) {
        self.queued = prompts;
        if self.auto_scroll {
            self.scroll_to_bottom();
        }
    }

    /// Show the steering messages the running turn has not picked up yet as muted
    /// `steering` rows after the output (and before the queued prompts).
    pub fn set_steering(&mut self, messages: Vec<String>) {
        if self.steering == messages {
            return;
        }
        self.steering = messages;
        if self.auto_scroll {
            self.scroll_to_bottom();
        }
    }

    /// The row of a prompt that has not been sent yet: a muted `user` chip, the `label`
    /// (`queued`, `steering`) and the text.
    fn waiting_rows(&self, label: &str, text: &str, width: usize) -> Vec<Line<'static>> {
        let muted = self.theme.style(SemanticRole::CanvasMuted);
        let line = Line::from(vec![
            Span::styled("▌", muted),
            Span::raw(" "),
            Span::styled(format!("{label} · {}", diff_view::clean(text)), muted),
        ]);
        wrap_block(vec![line], width, true)
    }

    /// A user message: every row led by the accent bar, on the surface tint.
    fn user_body(&self, lines: Vec<Line<'static>>, width: usize) -> Vec<Line<'static>> {
        let bar = self.theme.style(SemanticRole::Accent);
        let tint = Style::default().bg(self.theme.color(SemanticRole::Surface));
        wrap_block(lines, width, false)
            .into_iter()
            .map(|line| {
                let mut spans = vec![Span::styled("▌ ", bar)];
                spans.extend(line.spans);
                Line::from(spans).style(tint)
            })
            .collect()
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

    /// Rebuild the pane from a resumed session's durable events. Tool calls and results go
    /// through the ordinary event path so their collapsed rows and activity groups match a
    /// live transcript. Stream-only thinking, diffs and live tool output are intentionally not
    /// replayed; final assistant messages and tool results are authoritative.
    pub fn load_events(&mut self, events: &[Event]) {
        for event in events {
            match event {
                Event::Message(msg) => self.load_message(msg),
                Event::ToolCall(_) | Event::ToolResult(_) => self.handle_event(event),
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
                self.settle_running_calls();
                self.live_output.clear();
                self.add_notice(event);
            }
            Event::Compaction(_)
            | Event::ContextWarning(_)
            | Event::Question(_)
            | Event::Answer(_)
            | Event::SubAgentComplete(_)
            | Event::SubAgentError(_) => self.add_notice(event),
            Event::ToolCall(call) => self.add_or_update_tool_call(call.clone()),
            Event::ToolOutput(out) => self.append_live_output(&out.id, &out.chunk),
            Event::ToolResult(result) => {
                self.live_output.remove(&result.id);
                self.add_tool_result(result.clone());
            }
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
        self.push_item(RenderedMessage {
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
    }

    /// Append an item, dropping the oldest past [`MAX_MESSAGES`], and follow it while
    /// autoscroll is on.
    fn push_item(&mut self, item: RenderedMessage) {
        self.messages.push_back(item);
        if self.messages.len() > MAX_MESSAGES {
            if let Some(old) = self.messages.pop_front() {
                for tc in old.tool_calls {
                    self.open_groups.remove(&tc.call.id);
                }
            }
            self.selected = self.selected.and_then(|i| i.checked_sub(1));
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

        // Remove any streaming/thinking placeholder for this model call BEFORE checking
        // the previous completed message for activity-thinking cleanup.
        if rendered.message.role == MessageRole::Assistant
            && let Some(idx) = self.last_message_index()
            && (self.messages[idx].thinking_pending || self.messages[idx].is_streaming)
            && let Some(pending) = self.messages.remove(idx)
        {
            rendered.thinking_open = pending.thinking_open;
        }

        self.hide_completed_activity_thinking(&rendered.message);
        self.push_item(rendered);
    }

    /// Hide the reasoning from a completed Explore/Edit/Run turn once the next assistant
    /// message arrives. This is deliberately limited to presentation; both assistant entries
    /// and all tool events remain independently addressable in the transcript and session log.
    fn hide_completed_activity_thinking(&mut self, message: &Message) {
        if message.role != MessageRole::Assistant {
            return;
        }

        let Some(prev_idx) = self.last_message_index() else {
            return;
        };
        let previous = &mut self.messages[prev_idx];
        if previous.notice.is_some()
            || previous.message.role != MessageRole::Assistant
            || !previous.message.content.trim().is_empty()
            || previous.is_streaming
            || previous.thinking_pending
            || previous.tool_calls.is_empty()
            || !previous.tool_calls.iter().all(|tc| {
                activity_family(&tc.call).is_some()
                    && previous
                        .tool_results
                        .iter()
                        .any(|result| result.result.id == tc.call.id && result.result.ok)
            })
        {
            return;
        }

        previous.message.thinking = None;
        previous.thinking_open = None;
        previous.last_update = Instant::now();
    }

    /// Stream a thinking delta into the block above the answer that is being generated.
    fn append_thinking(&mut self, delta: &str, ts: u64) {
        if self.show_thinking == ShowThinking::Hidden || delta.is_empty() {
            return;
        }
        let last_message = self.last_message_index();
        match last_message.and_then(|i| self.messages.get_mut(i)) {
            Some(last)
                if last.message.role == MessageRole::Assistant
                    && (last.thinking_pending || last.is_streaming) =>
            {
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
            && (self.messages[idx].thinking_pending || self.messages[idx].is_streaming)
        {
            self.messages.remove(idx);
        }
    }

    /// The turn ended without a final message: keep what streamed, but it is no longer live.
    fn settle_pending_thinking(&mut self) {
        if let Some(idx) = self.last_message_index() {
            self.messages[idx].thinking_pending = false;
            self.messages[idx].is_streaming = false;
        }
    }

    /// Append a streaming token delta to the answer being generated. Each model call streams
    /// into its own block, which the final assistant message replaces.
    fn append_token(&mut self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        let live = self.last_message_index().filter(|&i| {
            let m = &self.messages[i];
            m.message.role == MessageRole::Assistant && (m.is_streaming || m.thinking_pending)
        });
        let Some(idx) = live else {
            self.push_item(RenderedMessage {
                message: Message {
                    role: MessageRole::Assistant,
                    content: delta.to_string(),
                    tool_calls: None,
                    tool_call_id: None,
                    ts: 0,
                    thinking: None,
                    extras: Default::default(),
                },
                tool_calls: Vec::new(),
                tool_results: Vec::new(),
                is_streaming: true,
                stream_cursor_pos: delta.len(),
                last_update: Instant::now(),
                thinking_open: None,
                thinking_pending: false,
                notice: None,
            });
            return;
        };
        let last = &mut self.messages[idx];
        last.message.content.push_str(delta);
        last.is_streaming = true;
        last.last_update = Instant::now();
        last.stream_cursor_pos = last.message.content.len();
        if self.auto_scroll {
            self.scroll_to_bottom();
        }
    }

    /// Add or update a tool call.
    fn add_or_update_tool_call(&mut self, call: ToolCall) {
        if let Some(idx) = self.last_message_index()
            && let Some(last) = self.messages.get_mut(idx)
            && last.message.role == MessageRole::Assistant
        {
            let was_visible = last.is_visible(self.show_thinking);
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
            if !was_visible && self.auto_scroll {
                self.scroll_to_bottom();
            }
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

    /// A turn that ends in cancellation or an error leaves no call running: the ones still
    /// waiting for a result stop spinning and show as failed.
    fn settle_running_calls(&mut self) {
        for msg in &mut self.messages {
            let RenderedMessage {
                tool_calls,
                tool_results,
                ..
            } = msg;
            for tc in tool_calls
                .iter_mut()
                .filter(|tc| tc.status == ToolCallStatus::Pending)
            {
                if !tool_results.iter().any(|r| r.result.id == tc.call.id) {
                    tc.status = ToolCallStatus::Error;
                }
            }
        }
    }

    /// Add a tool result.
    fn add_tool_result(&mut self, result: ToolResult) {
        if let Some(idx) = self.last_message_index()
            && let Some(last) = self.messages.get_mut(idx)
            && last.message.role == MessageRole::Assistant
        {
            let was_visible = last.is_visible(self.show_thinking);
            last.tool_results.push(RenderedToolResult {
                result,
                expanded: false,
            });
            last.last_update = Instant::now();
            if !was_visible && self.auto_scroll {
                self.scroll_to_bottom();
            }
        }
    }

    /// Set typing indicator (model is thinking between tokens).
    pub fn set_typing_indicator(&mut self, typing: bool) {
        self.typing_indicator = typing;
        if typing {
            self.last_typing_tick = Instant::now();
        }
    }

    /// Keep the newest output of a running tool call to show under its row.
    fn append_live_output(&mut self, id: &str, chunk: &str) {
        if !self.live_output.contains_key(id) && self.live_output.len() >= MAX_LIVE_CALLS {
            self.live_output.clear();
        }
        let live = self.live_output.entry(id.to_string()).or_default();
        live.push_str(chunk);
        if live.len() > LIVE_OUTPUT_BYTES {
            let mut cut = live.len() - LIVE_OUTPUT_BYTES;
            while !live.is_char_boundary(cut) {
                cut += 1;
            }
            live.drain(..cut);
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

    /// Scroll up by one unit/message: select the previous one and bring it into view.
    pub fn scroll_up(&mut self) {
        self.auto_scroll = false;
        if !self.unit_kinds.is_empty() {
            let i = self
                .selected
                .unwrap_or(self.unit_kinds.len().saturating_sub(1))
                .min(self.unit_kinds.len().saturating_sub(1));
            if i > 0 {
                self.selected = Some(i - 1);
            }
            self.reveal_selected = true;
            return;
        }
        let i = self
            .selected
            .unwrap_or(self.messages.len().saturating_sub(1));
        if let Some(prev) = self
            .messages
            .iter()
            .take(i)
            .rposition(|m| m.is_visible(self.show_thinking))
        {
            self.selected = Some(prev);
        }
        self.reveal_selected = true;
    }

    /// Scroll down by one unit/message: select the next one and bring it into view.
    pub fn scroll_down(&mut self) {
        if !self.unit_kinds.is_empty() {
            let i = self.selected.unwrap_or(0);
            if i + 1 < self.unit_kinds.len() {
                self.selected = Some(i + 1);
                self.reveal_selected = true;
            } else {
                self.scroll_to_bottom();
            }
            return;
        }
        let i = self.selected.unwrap_or(0);
        if let Some((next, _)) = self
            .messages
            .iter()
            .enumerate()
            .skip(i + 1)
            .find(|(_, m)| m.is_visible(self.show_thinking))
        {
            self.selected = Some(next);
            self.reveal_selected = true;
        } else {
            self.scroll_to_bottom();
        }
    }

    /// Scroll to bottom (latest unit/message) and follow the stream again.
    pub fn scroll_to_bottom(&mut self) {
        self.auto_scroll = true;
        self.reveal_selected = false;
        if !self.unit_kinds.is_empty() {
            self.selected = Some(self.unit_kinds.len() - 1);
        } else if !self.messages.is_empty() {
            self.selected = Some(self.messages.len() - 1);
        }
    }

    /// Rows the view can scroll down, as of the last render.
    fn max_scroll(&self) -> usize {
        self.total_rows.saturating_sub(self.view_rows)
    }

    /// Scroll the view by `delta` rows (negative is up). Reaching the end follows the
    /// stream again; scrolling up from it stops following.
    pub fn scroll_lines(&mut self, delta: isize) {
        let max = self.max_scroll();
        let from = if self.auto_scroll {
            max
        } else {
            self.scroll.min(max)
        };
        self.scroll = from.saturating_add_signed(delta).min(max);
        self.auto_scroll = self.scroll >= max;
        self.reveal_selected = false;
    }

    /// Scroll page up (a page is `page_size` rows, keeping one row of overlap).
    pub fn scroll_page_up(&mut self, page_size: usize) {
        self.scroll_lines(-(page_size.saturating_sub(1).max(1) as isize));
    }

    /// Scroll page down.
    pub fn scroll_page_down(&mut self, page_size: usize) {
        self.scroll_lines(page_size.saturating_sub(1).max(1) as isize);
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
        let Some(selected_idx) = self.selected else {
            return;
        };

        // If unit_kinds is populated (after render), use unit indices
        if !self.unit_kinds.is_empty() && selected_idx < self.unit_kinds.len() {
            // Handle cross-group first (same 4-step Enter cycle as intra-message groups)
            if let Some(UnitKind::CrossGroup(cg_idx)) = self.unit_kinds.get(selected_idx) {
                if let Some(group) = self.cross_groups.get(*cg_idx) {
                    let id = group.group_id.clone();
                    let start = group.start;
                    let end = group.end.min(self.messages.len().saturating_sub(1));
                    if mode != ShowThinking::Hidden
                        && thinking_text(&self.messages[start]).is_some()
                        && !thinking_is_open(&self.messages[start], mode)
                    {
                        self.toggle_thinking(start);
                        return;
                    }
                    if !self.open_groups.contains(&id) {
                        // 1. Closed -> open group
                        self.open_groups.insert(id);
                    } else if (start..=end)
                        .any(|m| self.messages[m].tool_calls.iter().any(|tc| !tc.expanded))
                    {
                        // 2. Open -> expand all calls
                        for msg in self.messages.iter_mut().take(end + 1).skip(start) {
                            for tc in &mut msg.tool_calls {
                                tc.expanded = true;
                            }
                        }
                    } else if (start..=end).any(|m| {
                        self.messages[m]
                            .tool_calls
                            .iter()
                            .any(|tc| tc.has_hidden_rows())
                    }) {
                        // 3. Expanded -> show all hidden diff rows
                        for msg in self.messages.iter_mut().take(end + 1).skip(start) {
                            for tc in &mut msg.tool_calls {
                                tc.show_all = true;
                            }
                        }
                    } else {
                        // 4. Everything open -> collapse all calls and close group
                        for msg in self.messages.iter_mut().take(end + 1).skip(start) {
                            for tc in &mut msg.tool_calls {
                                tc.expanded = false;
                                tc.show_all = false;
                            }
                        }
                        self.open_groups.remove(&id);
                    }
                }
                return;
            }
            // Single message
            if let Some(UnitKind::Single(msg_idx)) = self.unit_kinds.get(selected_idx) {
                if *msg_idx == usize::MAX {
                    return; // Steering/queued rows
                }
                if let Some(msg) = self.messages.get(*msg_idx) {
                    let has_thinking = mode != ShowThinking::Hidden && thinking_text(msg).is_some();
                    if has_thinking && !thinking_is_open(msg, mode) {
                        self.toggle_thinking(*msg_idx);
                        return;
                    }
                    let groups = Self::activity_groups(msg);
                    if let Some(&(start, _, _)) = groups.iter().find(|&&(start, _, _)| {
                        !self
                            .open_groups
                            .contains(&self.messages[*msg_idx].tool_calls[start].call.id)
                    }) {
                        self.toggle_group(*msg_idx, start);
                        return;
                    }
                    let msg = &mut self.messages[*msg_idx];
                    if msg.tool_calls.iter().any(|tc| !tc.expanded) {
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
                            self.open_groups.remove(&tc.call.id);
                        }
                    }
                }
            }
            return;
        }

        // Fallback: treat selected_idx as a message index (before first render)
        if let Some(msg) = self.messages.get(selected_idx) {
            let has_thinking = mode != ShowThinking::Hidden && thinking_text(msg).is_some();
            if has_thinking && !thinking_is_open(msg, mode) {
                self.toggle_thinking(selected_idx);
                return;
            }
            let groups = Self::activity_groups(msg);
            if let Some(&(start, _, _)) = groups.iter().find(|&&(start, _, _)| {
                !self
                    .open_groups
                    .contains(&self.messages[selected_idx].tool_calls[start].call.id)
            }) {
                self.toggle_group(selected_idx, start);
                return;
            }
            let msg = &mut self.messages[selected_idx];
            if msg.tool_calls.iter().any(|tc| !tc.expanded) {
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
                    self.open_groups.remove(&tc.call.id);
                }
            }
        }
    }

    fn toggle_group(&mut self, msg_idx: usize, call_idx: usize) {
        if let Some(call) = self
            .messages
            .get(msg_idx)
            .and_then(|m| m.tool_calls.get(call_idx))
        {
            let id = call.call.id.clone();
            if !self.open_groups.remove(&id) {
                self.open_groups.insert(id);
            }
        }
    }

    /// Track the pointer even when another pane consumes the mouse event.
    pub fn update_hover(&mut self, column: u16, row: u16) {
        self.hover = Some((column, row));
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
        self.scrollbar_hit = RRect::default();
        self.text_area = RRect::default();
    }

    /// Active text selection as an ordered `(start, end)` range; `None` if empty.
    fn selection_range(&self) -> Option<(TextPos, TextPos)> {
        let (a, b) = self.text_selection?;
        if a == b {
            None
        } else if a < b {
            Some((a, b))
        } else {
            Some((b, a))
        }
    }

    /// Currently selected text, or `None` when there is no non-empty selection.
    pub fn selected_text(&self) -> Option<String> {
        let ((start_row, start_col), (end_row, end_col)) = self.selection_range()?;
        if self.rendered_rows.is_empty() {
            return None;
        }
        let max_row = self.rendered_rows.len() - 1;
        let start_row = start_row.min(max_row);
        let end_row = end_row.min(max_row);
        if start_row == end_row {
            let line = &self.rendered_rows[start_row];
            let a = byte_at(line, start_col);
            let b = byte_at(line, end_col);
            let slice = &line[a.min(b)..a.max(b)];
            return (!slice.is_empty()).then(|| slice.to_string());
        }
        let mut out = String::new();
        let first = &self.rendered_rows[start_row];
        out.push_str(&first[byte_at(first, start_col)..]);
        for row in &self.rendered_rows[start_row + 1..end_row] {
            out.push('\n');
            out.push_str(row);
        }
        let last = &self.rendered_rows[end_row];
        out.push('\n');
        out.push_str(&last[..byte_at(last, end_col)]);
        (!out.is_empty()).then_some(out)
    }

    /// Clear any active text selection.
    pub fn clear_selection(&mut self) {
        self.text_selection = None;
        self.dragging_selection = false;
        self.pending_click = None;
    }

    /// Map a screen `(column, row)` to a `(rendered_row, char_col)` position.
    fn position_at(&self, column: u16, row: u16) -> TextPos {
        if self.rendered_rows.is_empty() || self.text_area.height == 0 {
            return (0, 0);
        }
        let vis_row = if row < self.text_area.y {
            0
        } else {
            ((row - self.text_area.y) as usize)
                .min(self.text_area.height.saturating_sub(1) as usize)
        };
        let abs_row = (self.scroll + vis_row).min(self.rendered_rows.len() - 1);
        let x = column.saturating_sub(self.text_area.x) as usize;
        let col = char_col_at(&self.rendered_rows[abs_row], x);
        (abs_row, col)
    }

    /// Perform a non-drag left click: select the message and toggle any clicked header.
    fn handle_click(&mut self, column: u16, row: u16) {
        if let Some((idx, line)) = self.hits.item_at(column, row) {
            self.auto_scroll = false;
            self.selected = Some(idx);
            self.reveal_selected = false;
            let header = self.headers.get(idx).and_then(|hs| {
                hs.iter()
                    .find(|(l, _, _)| *l == line as usize)
                    .map(|&(_, kind, item)| (kind, item))
            });
            if let Some((kind, item)) = header {
                match kind {
                    HeaderKind::Thinking => {
                        if let Some(UnitKind::Single(msg_idx)) = self.unit_kinds.get(idx)
                            && *msg_idx != usize::MAX
                        {
                            self.toggle_thinking(*msg_idx);
                        }
                    }
                    HeaderKind::Group => {
                        if let Some(UnitKind::Single(msg_idx)) = self.unit_kinds.get(idx)
                            && *msg_idx != usize::MAX
                        {
                            self.toggle_group(*msg_idx, item);
                        }
                    }
                    HeaderKind::CrossGroup => {
                        if let Some(UnitKind::CrossGroup(cg_idx)) = self.unit_kinds.get(idx)
                            && let Some(group) = self.cross_groups.get(*cg_idx)
                        {
                            let id = group.group_id.clone();
                            if !self.open_groups.remove(&id) {
                                self.open_groups.insert(id);
                            }
                        }
                    }
                    HeaderKind::CrossThinking(msg_idx) => {
                        self.toggle_thinking(msg_idx);
                    }
                    HeaderKind::CrossCall(msg_idx) => {
                        self.toggle_expand(msg_idx, true, item);
                    }
                    HeaderKind::CrossMoreRows(msg_idx) => {
                        self.show_all_rows(msg_idx, item);
                    }
                    HeaderKind::Call => {
                        if let Some(UnitKind::Single(msg_idx)) = self.unit_kinds.get(idx)
                            && *msg_idx != usize::MAX
                        {
                            self.toggle_expand(*msg_idx, true, item);
                        }
                    }
                    HeaderKind::Result => {
                        if let Some(UnitKind::Single(msg_idx)) = self.unit_kinds.get(idx)
                            && *msg_idx != usize::MAX
                        {
                            self.toggle_expand(*msg_idx, false, item);
                        }
                    }
                    HeaderKind::MoreRows => {
                        if let Some(UnitKind::Single(msg_idx)) = self.unit_kinds.get(idx)
                            && *msg_idx != usize::MAX
                        {
                            self.show_all_rows(*msg_idx, item);
                        }
                    }
                }
            }
        }
    }

    /// Scroll so the view sits where `row` is on the scrollbar track.
    fn scroll_to_track(&mut self, row: u16) {
        let track = self.scrollbar_hit;
        if track.height == 0 {
            return;
        }
        let max = self.max_scroll();
        let within = row.saturating_sub(track.y).min(track.height - 1) as usize;
        self.scroll = (within * max)
            .checked_div(track.height as usize - 1)
            .unwrap_or(0);
        self.auto_scroll = self.scroll >= max;
        self.reveal_selected = false;
    }

    /// Handle a mouse event. The wheel scrolls three rows a notch; the scrollbar can be
    /// clicked or dragged; a left click selects a message and, when it lands on a tool
    /// call/result header, expands or collapses it; a left drag selects text; a right click
    /// copies the selection.
    pub fn handle_mouse(&mut self, mouse: crossterm::event::MouseEvent) -> ConversationMouse {
        use crossterm::event::{MouseButton, MouseEventKind};
        self.update_hover(mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::Drag(MouseButton::Left) if self.dragging_scrollbar => {
                self.scroll_to_track(mouse.row);
                return ConversationMouse::Handled;
            }
            MouseEventKind::Up(MouseButton::Left) if self.dragging_scrollbar => {
                self.dragging_scrollbar = false;
                return ConversationMouse::Handled;
            }
            MouseEventKind::Drag(MouseButton::Left) if self.dragging_selection => {
                if self.text_area.height > 0 {
                    if mouse.row < self.text_area.y {
                        self.scroll_lines(-1);
                    } else if mouse.row >= self.text_area.y + self.text_area.height {
                        self.scroll_lines(1);
                    }
                }
                let pos = self.position_at(mouse.column, mouse.row);
                if let Some((anchor, _)) = self.text_selection {
                    self.text_selection = Some((anchor, pos));
                }
                self.auto_scroll = false;
                return ConversationMouse::Handled;
            }
            MouseEventKind::Up(MouseButton::Left) if self.dragging_selection => {
                self.dragging_selection = false;
                let click = self.pending_click.take();
                if self.selection_range().is_none() {
                    self.text_selection = None;
                    if let Some((col, row)) = click {
                        self.handle_click(col, row);
                    }
                }
                return ConversationMouse::Handled;
            }
            // A lost button release must not leave the pane holding the mouse.
            _ => {
                self.dragging_scrollbar = false;
                self.dragging_selection = false;
                self.pending_click = None;
            }
        }
        if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
            && super::rect_contains(self.scrollbar_hit, mouse.column, mouse.row)
        {
            self.text_selection = None;
            self.dragging_scrollbar = true;
            self.scroll_to_track(mouse.row);
            return ConversationMouse::Handled;
        }
        if !self.hits.contains(mouse.column, mouse.row) {
            return ConversationMouse::Ignored;
        }
        match mouse.kind {
            MouseEventKind::ScrollUp => self.scroll_lines(-WHEEL_ROWS),
            MouseEventKind::ScrollDown => self.scroll_lines(WHEEL_ROWS),
            MouseEventKind::Down(MouseButton::Left)
                if super::rect_contains(self.jump_hit, mouse.column, mouse.row) =>
            {
                self.text_selection = None;
                self.scroll_to_bottom();
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let pos = self.position_at(mouse.column, mouse.row);
                self.text_selection = Some((pos, pos));
                self.dragging_selection = true;
                self.pending_click = Some((mouse.column, mouse.row));
            }
            MouseEventKind::Down(MouseButton::Right) => {
                if let Some(text) = self.selected_text() {
                    self.text_selection = None;
                    return ConversationMouse::Copy(text);
                }
            }
            _ => {}
        }
        ConversationMouse::Handled
    }

    /// Render the conversation pane.
    pub fn render(&mut self, area: RRect, buf: &mut Buffer) {
        // Gutter and its gap (2) + the scrollbar column (1) + one spare cell.
        let wrap_width = (area.width as usize).saturating_sub(4).max(1);

        // Find activity groups in transcript order.
        self.cross_groups = self.find_cross_groups();

        // Build render units in O(N) using a cursor over the sorted cross-groups.
        let mut units: Vec<UnitKind> = Vec::new();
        let mut next_group = 0usize;
        let mut idx = 0usize;
        while idx < self.messages.len() {
            while next_group < self.cross_groups.len() && self.cross_groups[next_group].start < idx
            {
                next_group += 1;
            }
            if next_group < self.cross_groups.len() && self.cross_groups[next_group].start == idx {
                units.push(UnitKind::CrossGroup(next_group));
                idx = self.cross_groups[next_group].end + 1;
                next_group += 1;
                continue;
            }
            if !self.messages[idx].is_visible(self.show_thinking) {
                idx += 1;
                continue;
            }
            units.push(UnitKind::Single(idx));
            idx += 1;
        }

        // Record unit kinds (including steering/queued rows) before borrowing `self` for rendering.
        let waiting_count = self.steering.len() + self.queued.len();
        let message_unit_count = units.len();
        units.extend(std::iter::repeat_n(
            UnitKind::Single(usize::MAX),
            waiting_count,
        ));
        self.unit_kinds = units;
        if self.auto_scroll && !self.unit_kinds.is_empty() {
            self.selected = Some(self.unit_kinds.len() - 1);
        }

        // Render each message/cross-group unit, then append steering/queued rows once.
        let mut items = Vec::with_capacity(self.unit_kinds.len());
        let mut headers = Vec::with_capacity(self.unit_kinds.len());
        let mut assistant_started = false;
        for &kind in &self.unit_kinds[..message_unit_count] {
            match kind {
                UnitKind::CrossGroup(cg_idx) => {
                    let group = &self.cross_groups[cg_idx];
                    let open = self.open_groups.contains(&group.group_id);
                    let show_header = !assistant_started;
                    assistant_started = true;
                    let (lines, hdrs) =
                        self.render_cross_group(group, open, wrap_width, show_header);
                    items.push(lines);
                    headers.push(hdrs);
                }
                UnitKind::Single(msg_idx) => {
                    let msg = &self.messages[msg_idx];
                    let show_header = match msg.message.role {
                        MessageRole::User => {
                            assistant_started = false;
                            true
                        }
                        MessageRole::Assistant if !assistant_started => {
                            assistant_started = true;
                            true
                        }
                        MessageRole::Assistant => false,
                        _ => true,
                    };
                    let (lines, hdrs) = self.render_message(msg_idx, msg, wrap_width, show_header);
                    items.push(lines);
                    headers.push(hdrs);
                }
            }
        }

        for (label, texts) in [("steering", &self.steering), ("queued", &self.queued)] {
            for text in texts {
                items.push(self.waiting_rows(label, text, wrap_width));
                headers.push(Vec::new());
            }
        }

        let heights: Vec<usize> = items.iter().map(Vec::len).collect();
        let starts: Vec<usize> = heights
            .iter()
            .scan(0, |sum, h| {
                let start = *sum;
                *sum += h;
                Some(start)
            })
            .collect();

        // No frame: the gutter is column 0 and the scrollbar keeps the last column.
        buf.set_style(
            area,
            self.theme
                .style_bg(SemanticRole::CanvasFg, SemanticRole::CanvasBg),
        );
        let content = RRect::new(area.x, area.y, area.width.saturating_sub(1), area.height);

        // Where the view sits, in rows of all messages stacked: following the stream, or
        // where the user left it, moved only to bring the selection into view.
        let view = content.height as usize;
        let total: usize = heights.iter().sum();
        let max = total.saturating_sub(view);
        let mut selected = self.selected.and_then(|s| {
            let s = s.min(items.len().saturating_sub(1));
            (0..=s)
                .rev()
                .chain(s + 1..items.len())
                .find(|&i| heights.get(i).is_some_and(|&h| h > 0))
        });
        let mut scroll = if self.auto_scroll {
            max
        } else {
            self.scroll.min(max)
        };
        if let Some(sel) = selected.filter(|_| !items.is_empty()) {
            let (top, bottom) = (starts[sel], starts[sel] + heights[sel]);
            if self.reveal_selected {
                if top < scroll {
                    scroll = top;
                } else if bottom > scroll + view {
                    scroll = bottom.saturating_sub(view).min(top);
                }
            } else if !self.auto_scroll {
                // Scrolling moved the view off the selection: select what is in view.
                if bottom <= scroll {
                    selected = (0..items.len())
                        .find(|&i| heights[i] > 0 && starts[i] + heights[i] > scroll);
                } else if top >= scroll + view {
                    selected = (0..items.len())
                        .rev()
                        .find(|&i| heights[i] > 0 && starts[i] < scroll + view);
                }
            }
        }

        // Draw the visible rows.
        let canvas = self
            .theme
            .style_bg(SemanticRole::CanvasFg, SemanticRole::CanvasBg);
        let highlight = Style::default().bg(self.theme.color(SemanticRole::Selection));
        let marker = self.theme.style(SemanticRole::Accent);
        let text_x = content.x + 2;
        let text_width = content.width.saturating_sub(2);
        let text_area = RRect::new(text_x, content.y, text_width, content.height);
        let mut rendered_rows = Vec::with_capacity(total);
        for lines in &items {
            for line in lines {
                rendered_rows.push(line_plain_text(line));
            }
        }
        let selection = self.selection_range();
        let suppress_hover = self.dragging_selection || selection.is_some();
        for (i, lines) in items.iter().enumerate() {
            let (top, height) = (starts[i], heights[i]);
            if top + height <= scroll {
                continue;
            }
            if top >= scroll + view {
                break;
            }
            // The marker goes on the first row with content, past the role-change spacer.
            let marker_row = lines.iter().position(|l| l.width() > 0).unwrap_or(0);
            for line_no in 0..height {
                let row = top + line_no;
                if row < scroll || row >= scroll + view {
                    continue;
                }
                let y = content.y + (row - scroll) as u16;
                let row_area = RRect::new(content.x, y, content.width, 1);
                buf.set_style(row_area, canvas);
                if selected == Some(i) && line_no == marker_row {
                    buf.set_string(content.x, y, "▎", marker);
                }
                if let Some(line) = lines.get(line_no) {
                    line.clone()
                        .render(RRect::new(text_x, y, text_width, 1), buf);
                }
                if let Some(((start_row, start_col), (end_row, end_col))) = selection
                    && row >= start_row
                    && row <= end_row
                    && let Some(plain) = rendered_rows.get(row)
                {
                    let c0 = if row == start_row { start_col } else { 0 };
                    let c1 = if row == end_row {
                        end_col
                    } else {
                        plain.chars().count()
                    };
                    let x0 = display_col_of(plain, c0).min(text_width as usize);
                    let x1 = if row < end_row {
                        (display_col_of(plain, c1).max(x0 + 1)).min(text_width as usize)
                    } else {
                        display_col_of(plain, c1).min(text_width as usize)
                    };
                    if x1 > x0 {
                        buf.set_style(
                            RRect::new(text_x + x0 as u16, y, (x1 - x0) as u16, 1),
                            highlight,
                        );
                    }
                }
                if !suppress_hover
                    && self.hover.is_some_and(|(x, hover_y)| {
                        hover_y == y && super::rect_contains(content, x, hover_y)
                    })
                {
                    buf.set_style(row_area, highlight);
                }
            }
        }
        drop(items);
        self.text_area = text_area;
        self.rendered_rows = rendered_rows;
        self.hits
            .record_scrolled(content, scroll, heights.iter().copied());

        self.headers = headers;
        self.selected = selected;
        self.scroll = scroll;
        self.auto_scroll |= scroll >= max;
        self.total_rows = total;
        self.view_rows = view;
        self.reveal_selected = false;
        self.render_scrollbar(area, buf);
        self.render_jump_to_latest(content, buf);
    }

    /// A thin scrollbar in the pane's last column while the content is taller than the pane.
    fn render_scrollbar(&mut self, area: RRect, buf: &mut Buffer) {
        self.scrollbar_hit = RRect::default();
        let max = self.max_scroll();
        if max == 0 || area.height == 0 || area.width == 0 {
            return;
        }
        let track = area;
        let bar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .begin_symbol(None)
            .end_symbol(None)
            .track_symbol(Some("│"))
            .thumb_symbol("▐")
            .track_style(self.theme.style(SemanticRole::Faint))
            .thumb_style(self.theme.style(SemanticRole::CanvasMuted));
        // With `max + 1` positions and a viewport of `view_rows`, the thumb reaches both ends.
        let mut state = ScrollbarState::new(max + 1)
            .position(self.scroll)
            .viewport_content_length(self.view_rows);
        bar.render(track, buf, &mut state);
        self.scrollbar_hit = RRect::new(area.right() - 1, track.y, 1, track.height);
    }

    /// While scrolled away from the newest output, float a clickable "Jump to latest"
    /// button over the bottom-right corner of content.
    fn render_jump_to_latest(&mut self, content: RRect, buf: &mut Buffer) {
        self.jump_hit = RRect::default();
        if self.auto_scroll || self.scroll >= self.max_scroll() || content.height < 2 {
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
        buf.set_string(
            x,
            y,
            label,
            self.theme
                .style_bg(SemanticRole::Accent, SemanticRole::Surface),
        );
        self.jump_hit = RRect::new(x, y, w, 1);
    }

    /// Render a single message as its rows, plus the message-relative lines of its
    /// tool call/result headers as `(line, kind, index)` for mouse hit-testing.
    fn render_message(
        &self,
        idx: usize,
        msg: &RenderedMessage,
        width: usize,
        show_header: bool,
    ) -> MessageItem<'_> {
        if let Some(notice) = &msg.notice {
            return (self.notice_rows(notice, width), Vec::new());
        }
        let mut lines = Vec::new();
        let mut headers = Vec::new();

        let body_width = width.saturating_sub(2).max(1);
        // A role change gets a spacer row; the role glyph then leads its first row.
        if show_header {
            lines.push(Line::default());
        }
        let first_row = lines.len();

        match msg.message.role {
            MessageRole::User => {
                let mut spans = Vec::new();
                if msg.message.extras.steered {
                    spans.push(Span::styled(
                        "steered · ",
                        self.theme.style(SemanticRole::CanvasMuted),
                    ));
                }
                spans.push(Span::styled(
                    msg.message.content.clone(),
                    self.theme.style(SemanticRole::User),
                ));
                lines.extend(self.user_body(vec![Line::from(spans)], body_width));
            }
            MessageRole::Assistant => {
                let thinking = self.thinking_rows(msg, body_width);
                if !thinking.is_empty() {
                    headers.push((lines.len(), HeaderKind::Thinking, 0));
                    lines.extend(message_body(thinking, body_width));
                }
                lines.extend(message_body(
                    self.assistant_lines(msg, body_width),
                    body_width,
                ));
            }
            MessageRole::Tool | MessageRole::System => {
                lines.extend(message_body(
                    vec![Line::from(Span::styled(
                        msg.message.content.clone(),
                        self.theme.style(SemanticRole::System),
                    ))],
                    body_width,
                ));
            }
        }

        // Tool calls, each with its result on the same row
        let groups = Self::activity_groups(msg);
        for (tc_idx, tc) in msg.tool_calls.iter().enumerate() {
            if let Some(&(start, end, family)) = groups
                .iter()
                .find(|&&(start, end, _)| tc_idx >= start && tc_idx < end)
            {
                let open = self.open_groups.contains(&msg.tool_calls[start].call.id);
                if tc_idx == start {
                    headers.push((lines.len(), HeaderKind::Group, start));
                    lines.extend(wrap_block(
                        vec![self.group_row(msg, start, end, family, open)],
                        width,
                        false,
                    ));
                }
                if !open {
                    continue;
                }
            }
            let result = msg.tool_results.iter().find(|r| r.result.id == tc.call.id);
            headers.push((lines.len(), HeaderKind::Call, tc_idx));
            lines.extend(wrap_block(self.render_tool_call(tc, result), width, false));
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
            if result.is_none() && tc.status == ToolCallStatus::Pending {
                lines.extend(wrap_block(self.live_rows(&tc.call.id), width, false));
            }
        }

        // Results whose call has no row in this message
        for (tr_idx, tr) in msg.tool_results.iter().enumerate() {
            if msg.tool_calls.iter().any(|tc| tc.call.id == tr.result.id) {
                continue;
            }
            headers.push((lines.len(), HeaderKind::Result, tr_idx));
            lines.extend(wrap_block(
                self.render_tool_result(idx, tr_idx, tr),
                width,
                false,
            ));
        }

        if show_header {
            let glyph = match msg.message.role {
                MessageRole::User => None,
                MessageRole::Assistant => Some(("●", SemanticRole::Assistant)),
                MessageRole::Tool => Some(("◇", SemanticRole::Tool)),
                MessageRole::System => Some(("◇", SemanticRole::System)),
            };
            if let Some((glyph, role)) = glyph {
                lead_with(&mut lines, first_row, glyph, self.theme.style(role));
            }
        }

        // Truncate if too many lines (unless the user asked for whole diffs)
        if lines.len() > MAX_MESSAGE_LINES && !msg.tool_calls.iter().any(|tc| tc.show_all) {
            lines.truncate(MAX_MESSAGE_LINES);
            lines.push(Line::from(vec![Span::styled(
                "... (truncated) ",
                self.theme.style(SemanticRole::CanvasMuted),
            )]));
        }

        (lines, headers)
    }

    fn group_row(
        &self,
        msg: &RenderedMessage,
        start: usize,
        end: usize,
        family: ActivityFamily,
        open: bool,
    ) -> Line<'static> {
        let calls = &msg.tool_calls[start..end];
        let mut pending = 0;
        let mut failed = 0;
        let mut kinds = Vec::new();
        for name in family.kind_names() {
            let count = calls.iter().filter(|tc| tc.call.name == *name).count();
            if count > 0 {
                kinds.push(format!("{count} {name}"));
            }
        }
        for tc in calls {
            let result = msg.tool_results.iter().find(|r| r.result.id == tc.call.id);
            match result {
                Some(r) if !r.result.ok => failed += 1,
                None if tc.status == ToolCallStatus::Error => failed += 1,
                None if tc.status == ToolCallStatus::Pending => pending += 1,
                _ => {}
            }
        }
        let (glyph, role) = if failed > 0 {
            ("✗", SemanticRole::Error)
        } else if pending > 0 {
            (self.spinner_glyph(), SemanticRole::Pending)
        } else {
            ("✓", SemanticRole::Ok)
        };
        let mut status = String::new();
        if pending > 0 {
            status.push_str(&format!(" · {pending} running"));
        }
        if failed > 0 {
            status.push_str(&format!(" · {failed} failed"));
        }
        Line::from(vec![
            self.rail("  │ "),
            Span::styled(
                if open { "▼ " } else { "▶ " },
                self.theme.style(SemanticRole::CanvasMuted),
            ),
            Span::styled(glyph.to_string(), self.theme.style(role)),
            Span::styled(
                format!(" {} · {}", family.label(), kinds.join(", ")),
                self.theme.style(SemanticRole::Tool),
            ),
            Span::styled(status, self.theme.style(role)),
        ])
    }

    /// The `│` rail that tool, thinking and live rows hang from, drawn faint.
    fn rail(&self, indent: &'static str) -> Span<'static> {
        Span::styled(indent, self.theme.style(SemanticRole::Faint))
    }

    /// Row for a cross-message activity group.
    fn cross_group_row(&self, group: &CrossGroup, open: bool) -> Line<'static> {
        let kinds: Vec<String> = group
            .counts
            .iter()
            .map(|(name, count)| format!("{count} {name}"))
            .collect();
        let (glyph, role) = if group.failed > 0 {
            ("✗", SemanticRole::Error)
        } else if group.pending > 0 {
            (self.spinner_glyph(), SemanticRole::Pending)
        } else {
            ("✓", SemanticRole::Ok)
        };
        let mut status = String::new();
        if group.pending > 0 {
            status.push_str(&format!(" · {} running", group.pending));
        }
        if group.failed > 0 {
            status.push_str(&format!(" · {} failed", group.failed));
        }
        Line::from(vec![
            self.rail("  │ "),
            Span::styled(
                if open { "▼ " } else { "▶ " },
                self.theme.style(SemanticRole::CanvasMuted),
            ),
            Span::styled(glyph.to_string(), self.theme.style(role)),
            Span::styled(
                format!(
                    " {} · {}",
                    group.family.map_or("Activity", ActivityFamily::label),
                    kinds.join(", ")
                ),
                self.theme.style(SemanticRole::Tool),
            ),
            Span::styled(status, self.theme.style(role)),
        ])
    }

    /// Render a cross-message group (collapsed or expanded).
    fn render_cross_group(
        &self,
        group: &CrossGroup,
        open: bool,
        width: usize,
        show_header: bool,
    ) -> (Vec<Line<'_>>, Vec<HeaderLine>) {
        let mut lines = Vec::new();
        let mut headers = Vec::new();

        let first = &self.messages[group.start];
        let has_body = !first.message.content.trim().is_empty()
            || (self.show_thinking != ShowThinking::Hidden && thinking_text(first).is_some());
        if has_body {
            let mut body = first.clone();
            body.tool_calls.clear();
            body.tool_results.clear();
            let (body_lines, body_headers) =
                self.render_message(group.start, &body, width, show_header);
            lines.extend(body_lines);
            headers.extend(body_headers.into_iter().map(|(line, kind, item)| {
                let kind = if kind == HeaderKind::Thinking {
                    HeaderKind::CrossThinking(group.start)
                } else {
                    kind
                };
                (line, kind, item)
            }));
        } else if show_header {
            lines.push(Line::default());
        }

        // Group header row
        headers.push((lines.len(), HeaderKind::CrossGroup, 0));
        let first_row = lines.len();
        lines.extend(wrap_block(
            vec![self.cross_group_row(group, open)],
            width,
            false,
        ));
        if show_header && !has_body {
            lead_with(
                &mut lines,
                first_row,
                "●",
                self.theme.style(SemanticRole::Assistant),
            );
        }

        // Notices remain visible even while the surrounding activity is collapsed.
        for msg_idx in group.start..=group.end {
            let msg = &self.messages[msg_idx];
            if let Some(notice) = &msg.notice {
                lines.extend(self.notice_rows(notice, width));
                continue;
            }
            if !open {
                continue;
            }
            if msg_idx != group.start {
                let thinking = self.thinking_rows(msg, width.saturating_sub(2).max(1));
                if !thinking.is_empty() {
                    headers.push((lines.len(), HeaderKind::CrossThinking(msg_idx), 0));
                    lines.extend(message_body(thinking, width.saturating_sub(2).max(1)));
                }
            }
            for (tc_idx, tc) in msg.tool_calls.iter().enumerate() {
                let result = msg.tool_results.iter().find(|r| r.result.id == tc.call.id);

                headers.push((lines.len(), HeaderKind::CrossCall(msg_idx), tc_idx));
                lines.extend(wrap_block(self.render_tool_call(tc, result), width, false));

                if let (true, Some(diff)) = (tc.expanded, &tc.diff) {
                    let limit = (!tc.show_all).then_some(DIFF_ROWS);
                    let rows = diff_view::render_rows(&self.theme, diff, width, DIFF_INDENT, limit);
                    lines.extend(rows.lines);
                    if rows.hidden > 0 {
                        headers.push((lines.len(), HeaderKind::CrossMoreRows(msg_idx), tc_idx));
                        lines.extend(wrap_block(
                            vec![diff_view::more_row(&self.theme, rows.hidden, DIFF_INDENT)],
                            width,
                            false,
                        ));
                    }
                }
                if result.is_none() && tc.status == ToolCallStatus::Pending {
                    lines.extend(wrap_block(self.live_rows(&tc.call.id), width, false));
                }
            }
        }

        (lines, headers)
    }

    /// Rows of an assistant message's text, without the role chip.
    fn assistant_lines(&self, msg: &RenderedMessage, width: usize) -> Vec<Line<'static>> {
        #[cfg(not(feature = "markdown"))]
        let _ = width;
        if msg.message.content.trim().is_empty() && !msg.is_streaming {
            return Vec::new();
        }
        #[cfg(feature = "markdown")]
        let mut lines = render_markdown(
            &msg.message.content,
            &self.theme,
            width as u16,
            self.render_mode,
        );
        #[cfg(not(feature = "markdown"))]
        let mut lines = vec![Line::from(Span::styled(
            msg.message.content.clone(),
            self.theme.style(SemanticRole::CanvasFg),
        ))];
        if msg.is_streaming {
            if lines.is_empty() {
                lines.push(Line::default());
            }
            let spans = &mut lines.last_mut().unwrap().spans;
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
        }
        lines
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
                        self.rail(THINKING_INDENT),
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
                        self.rail(THINKING_INDENT),
                        Span::styled(format!("… {skipped} earlier lines"), style),
                    ]),
                );
            }
            rows.extend(body);
        }
        rows
    }

    /// Render a tool call as one row: what it acts on, then how it ended. A finished call
    /// shows its result's outcome and time; a failed one the first line of its error. Expanded,
    /// it lists the arguments (or the diff, drawn by the caller) and the output.
    fn render_tool_call(
        &self,
        tc: &RenderedToolCall,
        result: Option<&RenderedToolResult>,
    ) -> Vec<Line<'_>> {
        let mut lines = Vec::new();
        let indent = "  │ ";
        let expanded = tc.expanded;
        let muted = self.theme.style(SemanticRole::CanvasMuted);

        // Status badge: the result decides once there is one; a running call spins.
        let (status_glyph, status_role) = match (result, &tc.status) {
            (Some(r), _) if r.result.ok => ("✓", SemanticRole::Ok),
            (Some(_), _) | (None, ToolCallStatus::Error) => ("✗", SemanticRole::Error),
            (None, ToolCallStatus::Ok) => ("✓", SemanticRole::Ok),
            (None, ToolCallStatus::Pending) => (self.spinner_glyph(), SemanticRole::Pending),
        };

        let expand_glyph = if expanded { "▼" } else { "▶" };

        let mut header = vec![
            self.rail(indent),
            Span::styled(expand_glyph, muted),
            Span::raw(" "),
            Span::styled(status_glyph, self.theme.style(status_role)),
            Span::raw(" "),
            Span::styled(tc.call.name.clone(), self.chip_style(SemanticRole::Tool)),
        ];
        if let Some(diff) = &tc.diff {
            header.push(Span::raw(" "));
            header.extend(diff_view::summary_spans(&self.theme, diff));
        } else {
            let summary = tool_summary::summarize(&tc.call.name, &tc.call.args);
            if !summary.is_empty() {
                header.push(Span::raw(" "));
                header.push(Span::styled(
                    one_line(&summary, Some(SUMMARY_CHARS)),
                    self.theme.style(SemanticRole::System),
                ));
            }
        }
        if let Some(r) = result.map(|r| &r.result) {
            if !r.ok {
                let reason = one_line(r.output.lines().next().unwrap_or(""), Some(FAILURE_CHARS));
                if !reason.is_empty() {
                    header.push(Span::styled(
                        format!(" — {reason}"),
                        self.theme.style(SemanticRole::Error),
                    ));
                }
            }
            let truncated = if r.truncated { " · truncated" } else { "" };
            header.push(Span::styled(
                format!(" · {}{truncated}", duration_text(r.duration_ms)),
                muted,
            ));
        }
        lines.push(Line::from(header));

        if !expanded {
            return lines;
        }
        let detail = |text: &str, style: Style| {
            Line::from(vec![
                self.rail(indent),
                Span::raw("  "),
                Span::styled(diff_view::clean(text), style),
            ])
        };
        let more = || detail("... (truncated)", muted);

        // A diff (rendered by the caller) replaces the raw arguments.
        if tc.diff.is_none() {
            let args_str = serde_json::to_string_pretty(&tc.call.args).unwrap_or_default();
            lines.extend(args_str.lines().take(20).map(|l| detail(l, muted)));
            if args_str.lines().count() > 20 {
                lines.push(more());
            }
        }
        if let Some(r) = result.map(|r| &r.result)
            && !r.output.is_empty()
        {
            lines.push(detail("output:", muted));
            let output_style = self.theme.style(SemanticRole::System);
            lines.extend(r.output.lines().take(30).map(|l| detail(l, output_style)));
            if r.output.lines().count() > 30 {
                lines.push(more());
            }
        }

        lines
    }

    /// The newest lines a running tool has printed, muted under its row.
    fn live_rows(&self, id: &str) -> Vec<Line<'static>> {
        let Some(live) = self.live_output.get(id) else {
            return Vec::new();
        };
        let all: Vec<&str> = live.lines().collect();
        all[all.len().saturating_sub(LIVE_TAIL_LINES)..]
            .iter()
            .map(|line| {
                Line::from(vec![
                    self.rail("  │   "),
                    Span::styled(
                        diff_view::clean(line),
                        self.theme.style(SemanticRole::CanvasMuted),
                    ),
                ])
            })
            .collect()
    }

    /// The glyph of a running call: a braille spinner, or `⟳` with reduced motion.
    fn spinner_glyph(&self) -> &'static str {
        if self.reduced_motion {
            return "⟳";
        }
        let frame = self.created.elapsed().as_millis() / 100;
        TYPING_FRAMES[frame as usize % TYPING_FRAMES.len()]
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
            self.rail(indent),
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
                    self.rail(indent),
                    Span::raw("  "),
                    Span::styled(line.to_string(), self.theme.style(SemanticRole::System)),
                ]));
            }
            if tr.result.output.lines().count() > 30 {
                lines.push(Line::from(vec![
                    self.rail(indent),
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
        self.theme.style(role)
    }

    /// Consecutive same-family activity calls collapse; other tools stay as their own rows.
    fn activity_groups(msg: &RenderedMessage) -> Vec<(usize, usize, ActivityFamily)> {
        let mut groups = Vec::new();
        let mut start = 0;
        while start < msg.tool_calls.len() {
            let Some(family) = activity_family(&msg.tool_calls[start].call) else {
                start += 1;
                continue;
            };
            let mut end = start + 1;
            while end < msg.tool_calls.len()
                && activity_family(&msg.tool_calls[end].call) == Some(family)
            {
                end += 1;
            }
            if end - start > 1 {
                groups.push((start, end, family));
            }
            start = end;
        }
        groups
    }

    /// Find runs of tool calls until another visible message.
    fn find_cross_groups(&self) -> Vec<CrossGroup> {
        let mut groups = Vec::new();
        let mut start = 0;
        while start < self.messages.len() {
            if !self.activity_group_candidate(start, true) {
                start += 1;
                continue;
            }
            let mut end = start;
            let mut counts: Vec<(String, usize)> = Vec::new();
            let mut family = activity_family(&self.messages[start].tool_calls[0].call);
            let mut call_count = 0;
            let mut failed = 0;
            let mut pending = 0;

            while end < self.messages.len()
                && (self.activity_group_candidate(end, end == start)
                    || (end != start && self.activity_group_interstitial(end)))
            {
                let msg = &self.messages[end];
                for tc in &msg.tool_calls {
                    call_count += 1;
                    if activity_family(&tc.call) != family {
                        family = None;
                    }
                    if let Some((_, count)) =
                        counts.iter_mut().find(|(name, _)| *name == tc.call.name)
                    {
                        *count += 1;
                    } else {
                        counts.push((tc.call.name.clone(), 1));
                    }
                    let result = msg.tool_results.iter().find(|r| r.result.id == tc.call.id);
                    match result {
                        Some(r) if !r.result.ok => failed += 1,
                        None if tc.status == ToolCallStatus::Error => failed += 1,
                        None if tc.status == ToolCallStatus::Pending => pending += 1,
                        _ => {}
                    }
                }
                end += 1;
            }

            if call_count >= 2 {
                if let Some(family) = family {
                    counts.sort_by_key(|(name, _)| {
                        family
                            .kind_names()
                            .iter()
                            .position(|kind| *kind == name)
                            .unwrap_or(usize::MAX)
                    });
                }
                let group_id = self.messages[start].tool_calls[0].call.id.clone();
                groups.push(CrossGroup {
                    start,
                    end: end - 1,
                    group_id,
                    family,
                    counts,
                    failed,
                    pending,
                });
            }
            start = end;
        }
        groups
    }

    /// The first message may contain the text that introduces its tool calls.
    fn activity_group_candidate(&self, idx: usize, first: bool) -> bool {
        let msg = &self.messages[idx];
        msg.notice.is_none()
            && msg.message.role == MessageRole::Assistant
            && !msg.is_streaming
            && !msg.thinking_pending
            && (first || msg.message.content.trim().is_empty())
            && !msg.tool_calls.is_empty()
            && msg.tool_results.iter().all(|result| {
                msg.tool_calls
                    .iter()
                    .any(|call| call.call.id == result.result.id)
            })
    }

    fn activity_group_interstitial(&self, idx: usize) -> bool {
        let msg = &self.messages[idx];
        msg.notice.is_some()
            || (msg.message.role == MessageRole::Assistant
                && msg.message.content.trim().is_empty()
                && !msg.is_streaming
                && !msg.thinking_pending
                && msg.tool_calls.is_empty()
                && msg.tool_results.is_empty())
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
        let sel = self.selected?;
        match self.unit_kinds.get(sel) {
            Some(UnitKind::Single(msg_idx)) if *msg_idx != usize::MAX => Some(*msg_idx),
            Some(UnitKind::CrossGroup(cg_idx)) => self.cross_groups.get(*cg_idx).map(|g| g.start),
            Some(UnitKind::Single(_)) => None,
            None => Some(sel),
        }
    }

    /// Scroll to the first message (top).
    pub fn scroll_to_top(&mut self) {
        self.auto_scroll = false;
        self.reveal_selected = false;
        self.scroll = 0;
        if !self.messages.is_empty() {
            self.selected = Some(0);
        }
    }

    /// Whether a scrollbar or text-selection drag is in progress, so the pane gets the mouse even outside it.
    pub fn captures_mouse(&self) -> bool {
        self.dragging_scrollbar || self.dragging_selection
    }
}

/// Activity family for a call, if it participates in Explored/Edited/Ran grouping.
fn activity_family(call: &ToolCall) -> Option<ActivityFamily> {
    match call.name.as_str() {
        "read" | "grep" | "glob" => Some(ActivityFamily::Explore),
        "edit" | "write" | "delete" => Some(ActivityFamily::Edit),
        "run" => Some(ActivityFamily::Run),
        _ => None,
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

/// `24ms`, `1.2s`, `2m 05s`.
fn duration_text(ms: u64) -> String {
    match ms {
        0..1_000 => format!("{ms}ms"),
        1_000..60_000 => format!("{:.1}s", ms as f64 / 1_000.0),
        _ => format!("{}m {:02}s", ms / 60_000, ms / 1_000 % 60),
    }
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
                let lead = plain
                    .chars()
                    .take_while(|c| matches!(c, ' ' | '│' | '▕'))
                    .count();
                let rest: String = plain.chars().skip(lead).collect();
                let marker = if rest.starts_with("• ") {
                    2
                } else {
                    let digits = rest.chars().take_while(char::is_ascii_digit).count();
                    if digits > 0 && rest[digits..].starts_with(". ") {
                        digits + 2
                    } else {
                        0
                    }
                };
                (0, lead + marker)
            };
            super::wrap_line(line, width, keep, hang)
        })
        .collect()
}

/// Put `glyph` in place of the two-cell indent of row `row`, if that row has one. The
/// indent may be split over several spans by wrapping.
fn lead_with(lines: &mut [Line<'_>], row: usize, glyph: &'static str, style: Style) {
    let Some(line) = lines.get_mut(row) else {
        return;
    };
    let lead: String = line
        .spans
        .iter()
        .flat_map(|s| s.content.chars())
        .take(2)
        .collect();
    if lead != "  " {
        return;
    }
    let mut cut = 2;
    for span in line.spans.iter_mut() {
        let take = span.content.chars().take(cut).count();
        *span = Span::styled(
            span.content.chars().skip(take).collect::<String>(),
            span.style,
        );
        cut -= take;
        if cut == 0 {
            break;
        }
    }
    line.spans.retain(|s| !s.content.is_empty());
    line.spans
        .insert(0, Span::styled(format!("{glyph} "), style));
}

fn message_body(lines: Vec<Line<'static>>, width: usize) -> Vec<Line<'static>> {
    wrap_block(lines, width, false)
        .into_iter()
        .map(|line| {
            let mut spans = vec![Span::raw("  ")];
            spans.extend(line.spans);
            Line::from(spans)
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

    fn left_click(pane: &mut ConversationPane, col: u16, row: u16) -> ConversationMouse {
        use crossterm::event::{MouseButton, MouseEventKind};
        let down = pane.handle_mouse(crate::ui::components::test_util::click(col, row));
        if down != ConversationMouse::Handled {
            return down;
        }
        pane.handle_mouse(crate::ui::components::test_util::mouse(
            MouseEventKind::Up(MouseButton::Left),
            col,
            row,
        ))
    }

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

    #[cfg(feature = "markdown")]
    #[test]
    fn formatted_transcript_frames_keep_roles_and_body_structure_distinct() {
        let content = "## Summary\n\nUse `Model` and **tools**.\n\n- First\n- Second\n\n3. Third\n4. Fourth\n\n| Tool | Purpose |\n| --- | --- |\n| read | Inspect |\n| run | Test |\n\nSources: [One](https://one.example), [Two](https://two.example).";
        for theme in [Theme::default_dark(), Theme::default_light()] {
            let mut pane = ConversationPane::new(theme);
            for (role, text) in [
                (MessageRole::User, "Explain Model."),
                (MessageRole::Assistant, content),
            ] {
                pane.handle_event(&Event::Message(Message {
                    role,
                    content: text.to_string(),
                    tool_calls: None,
                    tool_call_id: None,
                    ts: 1,
                    thinking: None,
                    extras: Default::default(),
                }));
            }
            for (w, h) in [(80, 24), (120, 40)] {
                let area = RRect::new(0, 0, w, h);
                let mut buf = Buffer::empty(area);
                pane.render(area, &mut buf);
                // Text starts at column 2, after the selection gutter.
                let frame: Vec<String> = (0..h)
                    .map(|y| {
                        (2..w - 1)
                            .map(|x| buf[(x, y)].symbol())
                            .collect::<String>()
                            .trim_end()
                            .to_string()
                    })
                    .collect();
                assert_eq!(
                    &frame[..18],
                    [
                        "",
                        "▌ Explain Model.",
                        "",
                        "● Summary",
                        "",
                        "  Use Model and tools.",
                        "",
                        "  • First",
                        "  • Second",
                        "",
                        "  3. Third",
                        "  4. Fourth",
                        "",
                        "  Tool │ Purpose",
                        "  ──── │ ───────",
                        "  read │ Inspect",
                        "  run  │ Test",
                        "",
                    ],
                    "{frame:?}"
                );
                let sources = "Sources: One (https://one.example), Two (https://two.example).";
                assert_eq!(frame[18].trim(), sources);
                let theme = &pane.theme;
                assert_eq!(buf[(2, 1)].fg, theme.color(SemanticRole::Accent));
                assert_eq!(buf[(4, 1)].fg, theme.color(SemanticRole::User));
                assert_eq!(buf[(4, 1)].bg, theme.color(SemanticRole::Surface));
                assert_eq!(buf[(2, 3)].fg, theme.color(SemanticRole::Assistant));
                assert_eq!(buf[(0, 3)].symbol(), "▎", "the marker skips the spacer row");
                assert_ne!(
                    buf[(4, 5)].bg,
                    buf[(8, 5)].bg,
                    "code has a distinct background"
                );
                assert!(buf[(18, 5)].modifier.contains(Modifier::BOLD));

                pane.update_hover(20, 18);
                pane.render(area, &mut buf);
                assert!((2..w - 1).all(|x| !buf[(x, 18)].modifier.contains(Modifier::UNDERLINED)));
                assert_eq!(buf[(4, 18)].bg, pane.theme.color(SemanticRole::Selection));
            }
        }
    }

    #[cfg(feature = "markdown")]
    #[test]
    fn streaming_uses_the_same_markdown_layout_and_plain_mode_stays_literal() {
        let content = "## Heading\n\nUse `Model`.\n\n- one\n- two\n\n3. three\n4. four";
        let mut pane = ConversationPane::new(test_theme());
        pane.set_reduced_motion(true);
        pane.handle_event(&Event::Token(crate::events::Token {
            delta: content.to_string(),
            ts: 1,
        }));
        let streamed = pane.assistant_lines(&pane.messages[0], 70);
        let mut streamed_text = rows(&streamed);
        assert!(streamed_text.last_mut().unwrap().ends_with('|'));
        streamed_text.last_mut().unwrap().pop();
        pane.handle_event(&Event::Message(Message {
            role: MessageRole::Assistant,
            content: content.to_string(),
            tool_calls: None,
            tool_call_id: None,
            ts: 2,
            thinking: None,
            extras: Default::default(),
        }));
        assert_eq!(
            streamed_text,
            rows(&pane.assistant_lines(&pane.messages[0], 70))
        );

        pane.set_render_mode(RenderMode::Plain);
        assert_eq!(
            rows(&pane.assistant_lines(&pane.messages[0], 70)),
            content.lines().collect::<Vec<_>>()
        );
    }

    #[test]
    fn ordered_list_continuations_align_after_the_number() {
        let wrapped = wrap_block(vec![Line::from("12. alpha beta gamma delta")], 16, false);
        assert_eq!(rows(&wrapped), ["12. alpha beta", "    gamma delta"]);
    }

    #[test]
    fn jump_to_latest_button_shows_when_scrolled_up_and_returns_to_the_end() {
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

        assert_eq!(
            left_click(&mut pane, hit.x + 2, hit.y),
            ConversationMouse::Handled
        );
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
        let assistant = |content: &str| Message {
            role: MessageRole::Assistant,
            content: content.to_string(),
            tool_calls: None,
            tool_call_id: None,
            ts: 1,
            thinking: None,
            extras: Default::default(),
        };
        pane.handle_event(&crate::events::Event::Message(assistant("Hello")));
        for delta in ["Next ", "call"] {
            pane.handle_event(&crate::events::Event::Token(crate::events::Token {
                delta: delta.to_string(),
                ts: 2,
            }));
        }
        assert_eq!(pane.len(), 2);
        assert_eq!(pane.messages[0].message.content, "Hello");
        assert!(!pane.messages[0].is_streaming);
        assert_eq!(pane.messages[1].message.content, "Next call");
        assert!(pane.messages[1].is_streaming);

        pane.handle_event(&crate::events::Event::Message(assistant("Next call")));
        assert_eq!(pane.len(), 2);
        assert!(pane.messages.iter().all(|m| !m.is_streaming));
    }

    #[test]
    fn interleaved_text_and_thinking_keep_one_live_block() {
        let mut pane = ConversationPane::new(Theme::default_dark());
        pane.handle_event(&Event::token("Answer ".into(), 1));
        pane.handle_event(&Event::thinking("Check it.".into(), 2));
        pane.handle_event(&Event::token("continued.".into(), 3));
        assert_eq!(pane.messages.len(), 1);
        assert_eq!(pane.messages[0].message.content, "Answer continued.");
        pane.handle_event(&Event::Message(Message {
            role: MessageRole::Assistant,
            content: "Answer continued.".into(),
            tool_calls: None,
            tool_call_id: None,
            ts: 4,
            thinking: Some("Check it.".into()),
            extras: Default::default(),
        }));
        assert_eq!(pane.messages.len(), 1);
        assert!(!pane.messages[0].is_streaming);
        assert!(!pane.messages[0].thinking_pending);
    }

    #[test]
    fn child_events_do_not_modify_the_parent_stream() {
        for (width, height) in [(80, 24), (120, 40)] {
            let mut pane = ConversationPane::new(Theme::default_dark());
            pane.handle_event(&Event::token("Parent answer".into(), 1));
            for event in [
                Event::token("Child answer".into(), 2),
                Event::thinking("Child thought".into(), 3),
                Event::Message(Message {
                    role: MessageRole::Assistant,
                    content: "Child report".into(),
                    tool_calls: None,
                    tool_call_id: None,
                    ts: 4,
                    thinking: None,
                    extras: Default::default(),
                }),
            ] {
                pane.handle_event(&Event::SubAgentEvent(crate::events::SubAgentEvent {
                    subagent_id: "child".into(),
                    event: Box::new(event),
                }));
            }
            assert_eq!(pane.messages.len(), 1);
            assert_eq!(pane.messages[0].message.content, "Parent answer");
            let area = RRect::new(0, 0, width, height);
            let mut buffer = Buffer::empty(area);
            pane.render(area, &mut buffer);
            let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
            assert!(text.contains("Parent answer"));
            assert!(!text.contains("Child"));
        }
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

        // A spacer row, then the message text; the tool header is recorded per message.
        let (header_line, _, _) = pane.headers[0][0];
        left_click(&mut pane, 10, 1);
        assert!(!pane.messages[0].tool_calls[0].expanded);
        assert!(!pane.auto_scroll);

        left_click(&mut pane, 10, header_line as u16);
        assert!(pane.messages[0].tool_calls[0].expanded);
    }

    /// A pane of `n` two-row user messages (spacer and body).
    fn pane_of_messages(n: usize) -> ConversationPane {
        let mut pane = ConversationPane::new(test_theme());
        for i in 0..n {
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
        pane
    }

    #[test]
    fn test_mouse_wheel_scrolls_rows_and_returns_to_autoscroll_at_the_end() {
        use crate::ui::components::test_util::mouse;
        use crossterm::event::MouseEventKind;
        let mut pane = pane_of_messages(40);
        let area = RRect::new(0, 0, 80, 12); // 12 rows of content
        pane.render(area, &mut Buffer::empty(area));
        assert_eq!(pane.scroll, 68);

        pane.handle_mouse(mouse(MouseEventKind::ScrollUp, 10, 5));
        assert!(!pane.auto_scroll);
        assert_eq!(pane.scroll, 65, "three rows a notch");
        pane.render(area, &mut Buffer::empty(area));
        assert_eq!(pane.scroll, 65, "the view stays where the user left it");

        pane.handle_mouse(mouse(MouseEventKind::ScrollUp, 10, 5));
        assert_eq!(pane.scroll, 62);
        pane.handle_mouse(mouse(MouseEventKind::ScrollDown, 10, 5));
        assert!(!pane.auto_scroll);
        // Scrolling down to the end follows the stream again.
        pane.handle_mouse(mouse(MouseEventKind::ScrollDown, 10, 5));
        assert!(pane.auto_scroll);
    }

    #[test]
    fn wheel_scrolls_by_rows_inside_a_message_taller_than_the_view() {
        use crate::ui::components::test_util::mouse;
        use crossterm::event::MouseEventKind;
        let mut pane = ConversationPane::new(test_theme());
        pane.handle_event(&Event::Message(Message {
            role: MessageRole::Assistant,
            content: "Working".to_string(),
            tool_calls: None,
            tool_call_id: None,
            ts: 1,
            thinking: None,
            extras: Default::default(),
        }));
        for i in 0..30 {
            pane.handle_event(&Event::ToolCall(ToolCall {
                id: format!("c{i}"),
                name: "read".to_string(),
                args: serde_json::json!({"path": format!("f{i}.rs")}),
                status: ToolCallStatus::Ok,
            }));
        }
        pane.toggle_group(0, 0);
        let area = RRect::new(0, 0, 80, 12);
        let row_at = |pane: &mut ConversationPane, y: u16| {
            let mut buf = Buffer::empty(area);
            pane.render(area, &mut buf);
            (0..area.width)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect::<String>()
        };
        assert_eq!(pane.messages.len(), 1);
        pane.scroll_to_top();
        assert!(row_at(&mut pane, 1).contains("● Working"));

        pane.handle_mouse(mouse(MouseEventKind::ScrollDown, 10, 5));
        assert_eq!(pane.scroll, 3);
        let row = row_at(&mut pane, 0);
        assert!(row.contains("f0.rs"), "rows 0-2 scrolled off: {row}");
        assert_eq!(pane.selected(), Some(0));
    }

    #[test]
    fn a_scrollbar_shows_when_content_overflows_and_drags_the_view() {
        use crate::ui::components::test_util::{click, mouse};
        use crossterm::event::{MouseButton, MouseEventKind};
        let mut pane = pane_of_messages(40);
        let area = RRect::new(0, 0, 40, 12);
        let mut buf = Buffer::empty(area);
        pane.render(area, &mut buf);
        let column: String = (0..12).map(|y| buf[(39, y)].symbol().to_string()).collect();
        assert!(
            column.contains('▐') && column.contains('│'),
            "thin thumb on a track in the last column: {column:?}"
        );
        assert_eq!(
            column.chars().last(),
            Some('▐'),
            "at the end: thumb at the bottom"
        );
        assert_eq!(buf[(39, 0)].fg, pane.theme.color(SemanticRole::Faint));

        // Grab the track at the top: the view jumps to the start, and dragging down follows.
        assert_eq!(pane.handle_mouse(click(39, 0)), ConversationMouse::Handled);
        assert!(pane.captures_mouse());
        assert_eq!(pane.scroll, 0);
        pane.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 39, 11));
        assert_eq!(pane.scroll, 68);
        assert!(pane.auto_scroll);
        pane.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 39, 11));
        assert!(!pane.captures_mouse());

        // Everything fits: no scrollbar.
        let mut short = pane_of_messages(3);
        let mut buf = Buffer::empty(area);
        short.render(area, &mut buf);
        assert_eq!(short.scrollbar_hit, RRect::default());
    }

    #[test]
    fn page_keys_scroll_by_rows_not_messages() {
        let mut pane = pane_of_messages(40);
        let area = RRect::new(0, 0, 80, 12);
        pane.render(area, &mut Buffer::empty(area));
        pane.scroll_page_up(10);
        assert_eq!(pane.scroll, 59, "a page minus one row of overlap");
        pane.scroll_page_down(10);
        assert_eq!(pane.scroll, 68);
        assert!(pane.auto_scroll);
    }

    #[test]
    fn scrolling_off_the_selected_message_selects_one_in_view() {
        let mut pane = pane_of_messages(40);
        let area = RRect::new(0, 0, 80, 12);
        pane.render(area, &mut Buffer::empty(area));
        pane.scroll_lines(-20);
        pane.render(area, &mut Buffer::empty(area));
        let selected = pane.selected().unwrap();
        assert!((25..30).contains(&selected), "selected {selected}");
    }

    fn running_call(pane: &mut ConversationPane, id: &str, name: &str, args: serde_json::Value) {
        pane.handle_event(&Event::ToolCall(ToolCall {
            id: id.to_string(),
            name: name.to_string(),
            args,
            status: ToolCallStatus::Pending,
        }));
    }

    fn finished(id: &str, name: &str, ok: bool, output: &str, ms: u64) -> Event {
        Event::ToolResult(ToolResult {
            id: id.to_string(),
            name: name.to_string(),
            args: serde_json::Value::Null,
            output: output.to_string(),
            ok,
            duration_ms: ms,
            truncated: false,
            exit_code: None,
            timed_out: false,
            cancelled: false,
            images: Vec::new(),
        })
    }

    fn assistant_pane() -> ConversationPane {
        let mut pane = ConversationPane::new(test_theme());
        pane.set_reduced_motion(true);
        pane.handle_event(&Event::Message(Message {
            role: MessageRole::Assistant,
            content: "On it".to_string(),
            tool_calls: None,
            tool_call_id: None,
            ts: 1,
            thinking: None,
            extras: Default::default(),
        }));
        pane
    }

    #[test]
    fn reset_empties_the_pane_for_a_restored_session_and_keeps_display_settings() {
        let mut pane = assistant_pane();
        pane.set_show_thinking(ShowThinking::Hidden);
        pane.set_queued(vec!["later".to_string()]);
        let before = screen_text(&mut pane, 10);
        assert!(
            before.contains("On it") && before.contains("later"),
            "{before}"
        );

        pane.reset();
        pane.load_events(&[Event::Message(Message {
            role: MessageRole::Assistant,
            content: "Restored answer".to_string(),
            tool_calls: None,
            tool_call_id: None,
            ts: 2,
            thinking: None,
            extras: Default::default(),
        })]);

        let after = screen_text(&mut pane, 10);
        assert!(after.contains("Restored answer"), "{after}");
        assert!(
            !after.contains("On it"),
            "the old conversation is gone: {after}"
        );
        assert!(!after.contains("later"), "queued rows are gone: {after}");
        assert_eq!(pane.show_thinking, ShowThinking::Hidden);
    }

    fn screen_text(pane: &mut ConversationPane, h: u16) -> String {
        let area = RRect::new(0, 0, 100, h);
        let mut buf = Buffer::empty(area);
        pane.render(area, &mut buf);
        (0..h)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn completed_inspection_hides_the_previous_thinking_block() {
        let mut pane = ConversationPane::new(test_theme());
        pane.set_reduced_motion(true);
        pane.handle_event(&Event::Message(Message {
            role: MessageRole::Assistant,
            content: String::new(),
            tool_calls: None,
            tool_call_id: None,
            ts: 1,
            thinking: Some("first inspect files".to_string()),
            extras: Default::default(),
        }));
        running_call(
            &mut pane,
            "first",
            "grep",
            serde_json::json!({"pattern": "TODO"}),
        );
        pane.handle_event(&finished("first", "grep", true, "match", 1));
        pane.handle_event(&Event::Message(Message {
            role: MessageRole::Assistant,
            content: String::new(),
            tool_calls: Some(vec![ToolCall {
                id: "second".to_string(),
                name: "read".to_string(),
                args: serde_json::json!({"path": "src/lib.rs"}),
                status: ToolCallStatus::Pending,
            }]),
            tool_call_id: None,
            ts: 2,
            thinking: Some("then inspect implementation".to_string()),
            extras: Default::default(),
        }));

        assert!(pane.messages[0].message.thinking.is_none());
        assert_eq!(
            pane.messages[1].message.thinking.as_deref(),
            Some("then inspect implementation")
        );
        let text = screen_text(&mut pane, 18);
        assert!(text.contains("▶ ✓ grep"), "{text}");
    }

    #[test]
    fn completed_edit_turn_hides_the_previous_thinking_block() {
        let mut pane = ConversationPane::new(test_theme());
        pane.set_reduced_motion(true);
        pane.handle_event(&Event::Message(Message {
            role: MessageRole::Assistant,
            content: String::new(),
            tool_calls: None,
            tool_call_id: None,
            ts: 1,
            thinking: Some("patch the file".to_string()),
            extras: Default::default(),
        }));
        running_call(
            &mut pane,
            "e1",
            "edit",
            serde_json::json!({"path": "src/a.rs"}),
        );
        pane.handle_event(&finished("e1", "edit", true, "patched", 12));
        pane.handle_event(&Event::Message(Message {
            role: MessageRole::Assistant,
            content: String::new(),
            tool_calls: Some(vec![ToolCall {
                id: "e2".to_string(),
                name: "edit".to_string(),
                args: serde_json::json!({"path": "src/b.rs"}),
                status: ToolCallStatus::Pending,
            }]),
            tool_call_id: None,
            ts: 2,
            thinking: Some("next file".to_string()),
            extras: Default::default(),
        }));

        assert!(pane.messages[0].message.thinking.is_none());
        assert_eq!(
            pane.messages[1].message.thinking.as_deref(),
            Some("next file")
        );
    }

    #[test]
    fn completed_run_turn_hides_the_previous_thinking_block() {
        let mut pane = ConversationPane::new(test_theme());
        pane.set_reduced_motion(true);
        pane.handle_event(&Event::Message(Message {
            role: MessageRole::Assistant,
            content: String::new(),
            tool_calls: None,
            tool_call_id: None,
            ts: 1,
            thinking: Some("run the checks".to_string()),
            extras: Default::default(),
        }));
        running_call(
            &mut pane,
            "r1",
            "run",
            serde_json::json!({"command": "cargo", "args": ["test"]}),
        );
        pane.handle_event(&finished("r1", "run", true, "ok", 1200));
        pane.handle_event(&Event::Message(Message {
            role: MessageRole::Assistant,
            content: String::new(),
            tool_calls: Some(vec![ToolCall {
                id: "r2".to_string(),
                name: "run".to_string(),
                args: serde_json::json!({"command": "cargo", "args": ["clippy"]}),
                status: ToolCallStatus::Pending,
            }]),
            tool_call_id: None,
            ts: 2,
            thinking: Some("now clippy".to_string()),
            extras: Default::default(),
        }));

        assert!(pane.messages[0].message.thinking.is_none());
        assert_eq!(
            pane.messages[1].message.thinking.as_deref(),
            Some("now clippy")
        );
    }

    #[test]
    fn read_only_activity_groups_expand_and_preserve_failures_and_results() {
        let mut pane = assistant_pane();
        for (id, name) in [("r", "read"), ("g", "grep"), ("l", "glob")] {
            running_call(
                &mut pane,
                id,
                name,
                serde_json::json!({"path": "src", "pattern": "TODO"}),
            );
        }
        pane.handle_event(&finished("r", "read", true, "file contents", 5));
        pane.handle_event(&finished("g", "grep", false, "search failed", 5));
        let text = screen_text(&mut pane, 18);
        assert!(
            text.contains("▶ ✗ Explored · 1 read, 1 grep, 1 glob · 1 running · 1 failed"),
            "{text}"
        );
        assert!(!text.contains("search failed"));
        assert!(!text.contains("file contents"));
        let (line, _, _) = pane.headers[0]
            .iter()
            .find(|(_, kind, _)| *kind == HeaderKind::CrossGroup)
            .copied()
            .unwrap();
        assert_eq!(
            left_click(&mut pane, 8, line as u16),
            ConversationMouse::Handled
        );
        let text = screen_text(&mut pane, 18);
        assert!(text.contains("▼ ✗ Explored"), "{text}");
        assert!(text.contains("search failed"), "{text}");
        assert!(text.contains("▶ ✓ read"), "{text}");
        pane.toggle_expand(0, true, 0);
        assert!(screen_text(&mut pane, 18).contains("file contents"));
        pane.toggle_group(0, 0);
        assert!(!screen_text(&mut pane, 18).contains("file contents"));
        pane.handle_event(&finished("l", "glob", true, "src/lib.rs", 5));
        let text = screen_text(&mut pane, 18);
        assert!(!text.contains("running"), "{text}");
        assert!(text.contains("1 failed"), "{text}");
    }

    #[test]
    fn mixed_activity_groups_include_unknown_tools_and_enter_cycles_details() {
        let mut pane = assistant_pane();
        for (id, name) in [
            ("a", "read"),
            ("b", "glob"),
            ("c", "edit"),
            ("d", "run"),
            ("e", "mcp_read"),
            ("f", "grep"),
        ] {
            running_call(&mut pane, id, name, serde_json::json!({}));
            pane.handle_event(&finished(id, name, true, "result", 1));
        }
        let text = screen_text(&mut pane, 18);
        assert_eq!(text.matches("Activity").count(), 1, "{text}");
        for name in ["edit", "run", "mcp_read", "grep"] {
            assert!(text.contains(name), "{text}");
        }
        pane.toggle_selected();
        assert_eq!(pane.open_groups.len(), 1);
        assert!(pane.messages[0].tool_calls.iter().all(|tc| !tc.expanded));
        pane.toggle_selected();
        assert!(pane.messages[0].tool_calls.iter().all(|tc| tc.expanded));
        pane.toggle_selected();
        assert!(pane.open_groups.is_empty());
        assert!(pane.messages[0].tool_calls.iter().all(|tc| !tc.expanded));
    }

    #[test]
    fn edit_activity_groups_collapse_consecutive_calls() {
        let mut pane = assistant_pane();
        for (id, name, path) in [
            ("e1", "edit", "src/a.rs"),
            ("e2", "write", "src/b.rs"),
            ("e3", "delete", "src/c.rs"),
        ] {
            running_call(&mut pane, id, name, serde_json::json!({"path": path}));
            pane.handle_event(&finished(id, name, true, "ok", 8));
        }
        let text = screen_text(&mut pane, 18);
        assert!(
            text.contains("▶ ✓ Edited · 1 edit, 1 write, 1 delete"),
            "{text}"
        );
        assert!(!text.contains("▶ ✓ edit src/a.rs"), "{text}");
        assert!(!text.contains("▶ ✓ write src/b.rs"), "{text}");
    }

    #[test]
    fn run_activity_groups_preserve_failures_and_running_counts() {
        let mut pane = assistant_pane();
        running_call(
            &mut pane,
            "r1",
            "run",
            serde_json::json!({"command": "cargo", "args": ["test"]}),
        );
        running_call(
            &mut pane,
            "r2",
            "run",
            serde_json::json!({"command": "cargo", "args": ["clippy"]}),
        );
        running_call(
            &mut pane,
            "r3",
            "run",
            serde_json::json!({"command": "cargo", "args": ["fmt"]}),
        );
        pane.handle_event(&finished("r1", "run", true, "ok", 100));
        pane.handle_event(&finished("r2", "run", false, "error: bad", 50));
        let text = screen_text(&mut pane, 18);
        assert!(
            text.contains("▶ ✗ Ran · 3 run · 1 running · 1 failed"),
            "{text}"
        );
        assert!(!text.contains("error: bad"), "{text}");
        pane.toggle_group(0, 0);
        let text = screen_text(&mut pane, 18);
        assert!(text.contains("▼ ✗ Ran"), "{text}");
        assert!(text.contains("error: bad"), "{text}");
    }

    #[test]
    fn mixed_activity_families_merge_into_one_group() {
        let mut pane = assistant_pane();
        running_call(&mut pane, "e1", "edit", serde_json::json!({"path": "a.rs"}));
        running_call(&mut pane, "e2", "edit", serde_json::json!({"path": "b.rs"}));
        running_call(
            &mut pane,
            "r1",
            "run",
            serde_json::json!({"command": "cargo", "args": ["test"]}),
        );
        running_call(
            &mut pane,
            "r2",
            "run",
            serde_json::json!({"command": "cargo", "args": ["check"]}),
        );
        for id in ["e1", "e2", "r1", "r2"] {
            let name = if id.starts_with('e') { "edit" } else { "run" };
            pane.handle_event(&finished(id, name, true, "ok", 5));
        }
        let text = screen_text(&mut pane, 18);
        assert!(text.contains("▶ ✓ Activity · 2 edit, 2 run"), "{text}");
    }

    #[test]
    fn different_single_calls_form_one_activity_group() {
        let mut pane = assistant_pane();
        running_call(&mut pane, "e1", "edit", serde_json::json!({"path": "a.rs"}));
        pane.handle_event(&finished("e1", "edit", true, "ok", 5));
        running_call(&mut pane, "r1", "run", serde_json::json!({"command": "ls"}));
        pane.handle_event(&finished("r1", "run", true, "ok", 5));
        let text = screen_text(&mut pane, 18);
        assert!(text.contains("▶ ✓ Activity · 1 edit, 1 run"), "{text}");
    }

    #[test]
    fn selection_is_not_a_block_and_hover_changes_only_one_row_without_bold() {
        let mut pane = assistant_pane();
        pane.messages[0].message.content = "first line  \nsecond line".to_string();
        let area = RRect::new(0, 0, 80, 24);
        let canvas = pane.theme.color(SemanticRole::CanvasBg);
        let foreground = pane.theme.color(SemanticRole::CanvasFg);
        let mut buf = Buffer::empty(area);
        pane.render(area, &mut buf);
        for y in 1..3 {
            for x in 2..78 {
                assert_eq!(buf[(x, y)].bg, canvas);
                assert!(!buf[(x, y)].modifier.contains(Modifier::BOLD));
            }
        }
        assert_eq!(buf[(16, 1)].fg, foreground);
        pane.update_hover(20, 2);
        pane.render(area, &mut buf);
        assert_eq!(buf[(20, 1)].bg, canvas);
        assert_eq!(buf[(20, 2)].bg, pane.theme.color(SemanticRole::Selection));
        assert!(!buf[(20, 2)].modifier.contains(Modifier::BOLD));
        pane.update_hover(20, 24);
        pane.render(area, &mut buf);
        assert_eq!(buf[(20, 2)].bg, canvas);
    }

    #[test]
    fn a_call_row_says_what_it_acts_on_and_how_it_ended_on_one_row() {
        let mut pane = assistant_pane();
        running_call(
            &mut pane,
            "toolu_01Abc",
            "grep",
            serde_json::json!({"pattern": "TODO", "path": "src"}),
        );
        let running = screen_text(&mut pane, 10);
        assert!(running.contains("▶ ⟳ grep \"TODO\" in src"), "{running}");

        pane.handle_event(&finished(
            "toolu_01Abc",
            "grep",
            true,
            "src/a.rs:1: TODO",
            37,
        ));
        running_call(
            &mut pane,
            "toolu_02Def",
            "run",
            serde_json::json!({"command": "cargo", "args": ["test"]}),
        );
        pane.handle_event(&finished(
            "toolu_02Def",
            "run",
            false,
            "error: no such command\nmore",
            2_500,
        ));
        screen_text(&mut pane, 10);
        pane.toggle_selected();
        let text = screen_text(&mut pane, 10);
        assert!(text.contains("▶ ✓ grep \"TODO\" in src · 37ms"), "{text}");
        assert!(
            text.contains("▶ ✗ run cargo test — error: no such command · 2.5s"),
            "{text}"
        );
        assert!(!text.contains("toolu_"), "call ids are not shown:\n{text}");
        assert_eq!(
            text.matches("▶ ✓ grep").count(),
            1,
            "the result joins the call's row instead of adding one:\n{text}"
        );
    }

    #[test]
    fn expanding_a_call_shows_its_arguments_and_output() {
        let mut pane = assistant_pane();
        running_call(
            &mut pane,
            "c1",
            "read",
            serde_json::json!({"path": "a.txt"}),
        );
        pane.handle_event(&finished("c1", "read", true, "line one\nline two", 5));
        pane.toggle_expand(0, true, 0);
        let text = screen_text(&mut pane, 14);
        for expected in ["\"path\": \"a.txt\"", "output:", "line one", "line two"] {
            assert!(text.contains(expected), "{expected:?} missing:\n{text}");
        }
    }

    #[test]
    fn a_running_tool_shows_its_latest_output_until_it_finishes() {
        let mut pane = assistant_pane();
        running_call(
            &mut pane,
            "c1",
            "run",
            serde_json::json!({"command": "cargo"}),
        );
        let chunk = (1..=12)
            .map(|i| format!("compiling {i}\n"))
            .collect::<String>();
        pane.handle_event(&Event::ToolOutput(crate::events::ToolOutput {
            id: "c1".to_string(),
            name: "run".to_string(),
            seq: 0,
            chunk,
            ts: 0,
        }));
        let text = screen_text(&mut pane, 16);
        assert!(text.contains("compiling 12"), "{text}");
        assert!(text.contains("compiling 5"), "last 8 lines: {text}");
        assert!(
            !text.contains("compiling 4\n"),
            "older lines are dropped: {text}"
        );

        pane.handle_event(&finished("c1", "run", true, "done", 900));
        let text = screen_text(&mut pane, 16);
        assert!(!text.contains("compiling"), "{text}");
    }

    #[test]
    fn a_cancelled_turn_stops_the_running_call_from_spinning() {
        let mut pane = assistant_pane();
        running_call(
            &mut pane,
            "c1",
            "run",
            serde_json::json!({"command": "sleep"}),
        );
        pane.handle_event(&Event::interrupted(true));
        let text = screen_text(&mut pane, 10);
        assert!(text.contains("▶ ✗ run sleep"), "{text}");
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
                    pane.set_reduced_motion(true);
                    let text = screen_text(&mut pane, w, h);
                    assert!(text.contains("▶ ⟳ edit src/lib.rs +2 −1"), "{text}");
                    assert!(!text.contains("(e1)"), "no call id on the row");
                    assert!(!text.contains("@@"), "collapsed rows hide the hunks");
                }
            }
        }

        #[test]
        fn expanded_successful_diff_keeps_the_tool_output() {
            let mut pane = pane_with(diff_of("a\n", "b\n"), true);
            pane.handle_event(&finished("e1", "edit", true, "updated src/lib.rs", 1));
            pane.toggle_expand(0, true, 0);
            let text = screen_text(&mut pane, 100, 24);
            assert!(text.contains("@@ -1 +1 @@"), "{text}");
            assert!(text.contains("output:"), "{text}");
            assert!(text.contains("updated src/lib.rs"), "{text}");
            assert!(
                !text.contains("\"path\""),
                "arguments remain replaced by the diff"
            );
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

            assert_eq!(
                left_click(&mut pane, 10, more as u16),
                ConversationMouse::Handled
            );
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
        fn one_header_covers_thinking_tools_and_streamed_text_across_a_notice() {
            let mut pane = ConversationPane::new(test_theme());
            pane.set_reduced_motion(true);
            let user = |content| {
                Event::Message(Message {
                    role: MessageRole::User,
                    ..answer(None, content)
                })
            };
            pane.handle_event(&user("Run a check"));
            think(&mut pane, "check first");
            pane.handle_event(&Event::Message(answer(Some("check first"), "")));
            running_call(
                &mut pane,
                "check",
                "run",
                serde_json::json!({"command": "check"}),
            );
            pane.handle_event(&finished("check", "run", false, "failed", 5));
            pane.handle_event(&Event::context_warning(ContextWarning {
                level: ContextWarningLevel::Warning,
                used_tokens: 7_000,
                max_tokens: 8_000,
                ts: 2,
            }));
            think(&mut pane, "explain the failure");
            pane.handle_event(&Event::token("The check failed.".to_string(), 3));

            for (w, h) in [(80, 24), (120, 40)] {
                let shown = text(&mut pane, w, h);
                assert_eq!(shown.matches('●').count(), 1, "{shown}");
                let at = |needle| shown.find(needle).unwrap_or_else(|| panic!("{shown}"));
                assert!(
                    at("● ▶ thinking · 2 words") < at("✗ run check")
                        && at("✗ run check") < at("Context nearly full")
                        && at("Context nearly full") < at("thinking · 3 words")
                        && at("thinking · 3 words") < at("The check failed.")
                );
            }

            pane.handle_event(&Event::Message(answer(
                Some("explain the failure"),
                "The check failed.",
            )));
            let row = screen(&mut pane, 80, 24)
                .iter()
                .position(|row| row.contains("thinking · 3 words"))
                .unwrap();
            assert_eq!(
                left_click(&mut pane, 10, row as u16),
                ConversationMouse::Handled
            );
            assert!(text(&mut pane, 80, 24).contains("explain the failure"));

            pane.handle_event(&user("What next?"));
            pane.handle_event(&Event::Message(answer(None, "Inspect the output.")));
            let shown = text(&mut pane, 80, 24);
            assert_eq!(shown.matches('●').count(), 2, "{shown}");
            assert!(
                shown
                    .rsplit_once('●')
                    .unwrap()
                    .1
                    .contains("Inspect the output.")
            );
        }

        #[test]
        fn no_header_or_hit_for_hidden_thinking_until_visible_activity() {
            let mut pane = ConversationPane::new(test_theme());
            pane.set_show_thinking(ShowThinking::Hidden);
            let hidden = Event::Message(answer(Some("hidden thought"), ""));
            pane.handle_event(&hidden);
            pane.handle_event(&Event::Message(answer(None, "")));
            assert!(!text(&mut pane, 80, 24).contains('●'));
            assert_eq!(pane.total_rows, 0);

            running_call(
                &mut pane,
                "run",
                "run",
                serde_json::json!({"command": "pwd"}),
            );
            let tool_row = screen(&mut pane, 80, 24)
                .iter()
                .position(|row| row.contains("run pwd"))
                .unwrap();
            assert_eq!(tool_row, 1, "the first visible item, after the spacer");
            assert!(screen(&mut pane, 80, 24)[1].contains("● │ ▶"));
            assert_eq!(
                left_click(&mut pane, 10, tool_row as u16),
                ConversationMouse::Handled
            );
            assert!(pane.messages[1].tool_calls[0].expanded);

            let mut resumed = ConversationPane::new(test_theme());
            resumed.set_show_thinking(ShowThinking::Hidden);
            resumed.load_events(&[
                hidden,
                Event::Message(answer(None, "First visible text.")),
                Event::Message(answer(Some("more hidden thought"), "")),
                Event::Message(answer(None, "More text.")),
            ]);
            let rows = screen(&mut resumed, 80, 24);
            assert!(rows[1].contains("● First visible text."), "{rows:?}");
            assert!(rows[2].contains("More text."), "{rows:?}");
            resumed.scroll_up();
            assert_eq!(resumed.selected(), Some(1), "skip hidden history entries");
        }

        #[test]
        fn collapsed_is_one_row_above_the_answer() {
            for (w, h) in [(80, 24), (120, 40)] {
                let mut pane = pane_with(ShowThinking::Collapsed, "Use the cheaper one.");
                let rows = screen(&mut pane, w, h);
                let head = rows
                    .iter()
                    .position(|r| r.contains("● ▶ thinking · 10 words"))
                    .expect("thinking row led by the role glyph");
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
            assert!(shown.contains("● Use the cheaper one."), "{shown}");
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
            assert_eq!(
                left_click(&mut pane, 10, head as u16),
                ConversationMouse::Handled
            );
            assert!(text(&mut pane, 80, 24).contains("compare the two options"));
            let head = screen(&mut pane, 80, 24)
                .iter()
                .position(|r| r.contains("▼ thinking"))
                .unwrap();
            assert_eq!(
                left_click(&mut pane, 10, head as u16),
                ConversationMouse::Handled
            );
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
            let header = rows.iter().position(|r| r.contains("● ▶ thinking"));
            assert!(header.is_some(), "{rows:?}");
            assert!(!rows.iter().any(|r| r.trim() == "●"), "no empty answer row");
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
            assert!(at("▌ go") < at("⟳ Retry 1/3") && at("⟳ Retry 1/3") < at("⇄ Compacted"));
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

    mod queued {
        use super::*;

        fn screen(pane: &mut ConversationPane, w: u16, h: u16) -> String {
            let area = RRect::new(0, 0, w, h);
            let mut buf = Buffer::empty(area);
            pane.render(area, &mut buf);
            (0..h)
                .map(|y| {
                    (0..w)
                        .map(|x| buf[(x, y)].symbol().to_string())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        }

        fn user(content: &str) -> Event {
            Event::Message(Message {
                role: MessageRole::User,
                content: content.to_string(),
                tool_calls: None,
                tool_call_id: None,
                ts: 1,
                thinking: None,
                extras: Default::default(),
            })
        }

        #[test]
        fn queued_prompts_show_as_muted_rows_after_the_output_at_both_sizes() {
            for (w, h) in [(80, 24), (120, 40)] {
                let mut pane = ConversationPane::new(Theme::default_dark());
                pane.handle_event(&user("fix the bug"));
                pane.set_queued(vec!["then add a test".into(), "and update docs".into()]);
                // Output that arrives while they wait stays above them.
                pane.handle_event(&Event::Message(Message {
                    role: MessageRole::Assistant,
                    content: "on it".to_string(),
                    tool_calls: None,
                    tool_call_id: None,
                    ts: 2,
                    thinking: None,
                    extras: Default::default(),
                }));
                let shown = screen(&mut pane, w, h);
                let at = |needle: &str| shown.find(needle).unwrap_or_else(|| panic!("{needle}"));
                assert!(at("queued · then add a test") > at("on it"), "{shown}");
                assert!(at("queued · and update docs") > at("queued · then add a test"));
                assert_eq!(pane.len(), 2, "queued prompts are not messages");
            }
        }

        #[test]
        fn a_long_queued_prompt_wraps_and_an_empty_queue_shows_nothing() {
            let mut pane = ConversationPane::new(Theme::default_dark());
            pane.set_queued(vec!["word ".repeat(30)]);
            let shown = screen(&mut pane, 40, 12);
            assert!(shown.contains("queued · word"), "{shown}");
            assert!(shown.matches("word").count() >= 30, "wrapped, not cut");

            pane.set_queued(Vec::new());
            assert!(!screen(&mut pane, 40, 12).contains("queued"));
        }

        #[test]
        fn steering_rows_come_before_queued_rows_and_delivered_ones_are_marked() {
            for (w, h) in [(80, 24), (120, 40)] {
                let mut pane = ConversationPane::new(Theme::default_dark());
                pane.handle_event(&user("build the api"));
                pane.set_queued(vec!["then docs".into()]);
                pane.set_steering(vec!["use sqlite".into()]);
                let shown = screen(&mut pane, w, h);
                let at = |needle: &str| shown.find(needle).unwrap_or_else(|| panic!("{needle}"));
                assert!(at("steering · use sqlite") > at("build the api"), "{shown}");
                assert!(at("queued · then docs") > at("steering · use sqlite"));
                assert_eq!(pane.len(), 1, "pending rows are not messages");

                // The loop took it: the pending row goes and the message shows as steered.
                pane.set_steering(Vec::new());
                pane.handle_event(&Event::Message(Message {
                    role: MessageRole::User,
                    content: "use sqlite".to_string(),
                    tool_calls: None,
                    tool_call_id: None,
                    ts: 2,
                    thinking: None,
                    extras: crate::model::MessageExtras {
                        steered: true,
                        ..Default::default()
                    },
                }));
                let shown = screen(&mut pane, w, h);
                assert!(!shown.contains("steering ·"), "{shown}");
                assert!(shown.contains("steered · use sqlite"), "{shown}");
            }
        }
    }

    mod cross_groups {
        use super::*;
        use crate::events::{Event, Message, MessageRole, ToolCall, ToolCallStatus, ToolResult};
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect as RRect;

        fn assistant_pane() -> ConversationPane {
            let mut pane = ConversationPane::new(test_theme());
            pane.set_reduced_motion(true);
            pane.handle_event(&Event::Message(Message {
                role: MessageRole::Assistant,
                content: "On it".to_string(),
                tool_calls: None,
                tool_call_id: None,
                ts: 1,
                thinking: None,
                extras: Default::default(),
            }));
            pane
        }

        fn running_call(
            pane: &mut ConversationPane,
            id: &str,
            name: &str,
            args: serde_json::Value,
        ) {
            pane.handle_event(&Event::ToolCall(ToolCall {
                id: id.to_string(),
                name: name.to_string(),
                args,
                status: ToolCallStatus::Pending,
            }));
        }

        fn finished(id: &str, name: &str, ok: bool, output: &str, ms: u64) -> Event {
            Event::ToolResult(ToolResult {
                id: id.to_string(),
                name: name.to_string(),
                args: serde_json::Value::Null,
                output: output.to_string(),
                ok,
                duration_ms: ms,
                truncated: false,
                exit_code: None,
                timed_out: false,
                cancelled: false,
                images: Vec::new(),
            })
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

        fn add_assistant_with_call(
            pane: &mut ConversationPane,
            call_id: &str,
            name: &str,
            args: serde_json::Value,
            output: &str,
            ms: u64,
        ) {
            // Add empty assistant message
            pane.handle_event(&Event::Message(Message {
                role: MessageRole::Assistant,
                content: String::new(),
                tool_calls: None,
                tool_call_id: None,
                ts: pane.messages.len() as u64 + 1,
                thinking: None,
                extras: Default::default(),
            }));
            // Add tool call
            running_call(pane, call_id, name, args);
            // Finish tool call
            pane.handle_event(&finished(call_id, name, true, output, ms));
        }

        #[test]
        fn cross_message_group_forms_from_consecutive_single_read_only_calls() {
            let mut pane = assistant_pane();
            // First assistant message with one read call
            running_call(&mut pane, "c1", "read", serde_json::json!({"path": "a.rs"}));
            pane.handle_event(&finished("c1", "read", true, "content a", 10));
            // Second assistant message with one grep call
            add_assistant_with_call(
                &mut pane,
                "c2",
                "grep",
                serde_json::json!({"pattern": "TODO"}),
                "match found",
                5,
            );
            // Third assistant message with one glob call
            add_assistant_with_call(
                &mut pane,
                "c3",
                "glob",
                serde_json::json!({"pattern": "*.rs"}),
                "lib.rs",
                3,
            );

            let text = screen_text(&mut pane, 100, 20);
            assert!(text.contains("On it"), "{text}");
            assert!(
                text.contains("▶ ✓ Explored · 1 read, 1 grep, 1 glob"),
                "{text}"
            );
            assert!(!text.contains("▶ ✓ read a.rs"), "{text}");
            assert!(!text.contains("match found"), "{text}");
            assert!(!text.contains("lib.rs"), "{text}");
        }

        #[test]
        fn cross_message_group_expands_on_click() {
            let mut pane = assistant_pane();
            // First assistant message with one read call
            running_call(&mut pane, "c1", "read", serde_json::json!({"path": "a.rs"}));
            pane.handle_event(&finished("c1", "read", true, "content a", 10));
            // Second assistant message with one grep call
            add_assistant_with_call(
                &mut pane,
                "c2",
                "grep",
                serde_json::json!({"pattern": "TODO"}),
                "match found",
                5,
            );

            let text = screen_text(&mut pane, 100, 20);
            assert!(text.contains("▶ ✓ Explored · 1 read, 1 grep"), "{text}");

            add_assistant_with_call(
                &mut pane,
                "c3",
                "glob",
                serde_json::json!({"pattern": "*.rs"}),
                "lib.rs",
                3,
            );

            pane.render(
                RRect::new(0, 0, 100, 20),
                &mut Buffer::empty(RRect::new(0, 0, 100, 20)),
            );
            pane.scroll_to_bottom();

            let text = screen_text(&mut pane, 100, 20);
            assert!(
                text.contains("▶ ✓ Explored · 1 read, 1 grep, 1 glob"),
                "{text}"
            );

            // Find the group row and click it - render first to populate hits, then find the cross-group header position
            let text = screen_text(&mut pane, 100, 20);
            // Find the line containing the cross-group header (text lines are 0-indexed from buffer top including borders)
            let abs_row = text.lines().position(|l| l.contains("Explored")).unwrap();
            assert_eq!(
                left_click(&mut pane, 8, abs_row as u16),
                ConversationMouse::Handled
            );

            let text = screen_text(&mut pane, 100, 20);
            assert!(text.contains("▼ ✓ Explored"), "{text}");
            // Expanded: should show individual call rows
            assert!(text.contains("▶ ✓ grep"), "{text}");
            assert!(text.contains("▶ ✓ glob"), "{text}");
        }

        #[test]
        fn cross_message_group_includes_different_tool_families() {
            let mut pane = assistant_pane();
            // read call
            running_call(&mut pane, "c1", "read", serde_json::json!({"path": "a.rs"}));
            pane.handle_event(&finished("c1", "read", true, "content a", 10));
            add_assistant_with_call(
                &mut pane,
                "c2",
                "edit",
                serde_json::json!({"path": "b.rs", "old_str": "x", "new_str": "y"}),
                "edited",
                5,
            );

            let text = screen_text(&mut pane, 100, 20);
            assert!(text.contains("▶ ✓ Activity · 1 read, 1 edit"), "{text}");
            pane.toggle_selected();
            let text = screen_text(&mut pane, 100, 20);
            assert!(
                text.find("▶ ✓ read").unwrap() < text.find("▶ ✓ edit").unwrap(),
                "{text}"
            );
        }

        #[test]
        fn cross_message_group_shows_pending_calls() {
            let mut pane = assistant_pane();
            // read call
            running_call(&mut pane, "c1", "read", serde_json::json!({"path": "a.rs"}));
            pane.handle_event(&finished("c1", "read", true, "content a", 10));
            pane.handle_event(&Event::Message(Message {
                role: MessageRole::Assistant,
                content: String::new(),
                tool_calls: None,
                tool_call_id: None,
                ts: 2,
                thinking: None,
                extras: Default::default(),
            }));
            running_call(
                &mut pane,
                "c2",
                "grep",
                serde_json::json!({"pattern": "TODO"}),
            );
            let text = screen_text(&mut pane, 100, 20);
            assert!(
                text.contains("Explored · 1 read, 1 grep · 1 running"),
                "{text}"
            );
            pane.handle_event(&Event::ToolOutput(crate::events::ToolOutput {
                id: "c2".into(),
                name: "grep".into(),
                chunk: "live search output".into(),
                seq: 0,
                ts: 0,
            }));
            pane.toggle_selected();
            let text = screen_text(&mut pane, 100, 20);
            assert!(text.contains("live search output"), "{text}");
            pane.handle_event(&finished("c2", "grep", false, "search failed", 5));
            let text = screen_text(&mut pane, 100, 20);
            assert!(
                text.contains("▼ ✗ Explored · 1 read, 1 grep · 1 failed"),
                "{text}"
            );
            assert!(text.contains("search failed"), "{text}");
            assert!(!text.contains("live search output"), "{text}");
        }

        #[test]
        fn visible_model_messages_split_activity_groups() {
            let mut pane = assistant_pane();
            running_call(&mut pane, "c1", "read", serde_json::json!({"path": "a.rs"}));
            pane.handle_event(&finished("c1", "read", true, "ok", 1));
            add_assistant_with_call(
                &mut pane,
                "c2",
                "edit",
                serde_json::json!({"path": "a.rs"}),
                "ok",
                1,
            );
            pane.handle_event(&Event::Message(Message {
                role: MessageRole::Assistant,
                content: "Now checking the result.".into(),
                tool_calls: None,
                tool_call_id: None,
                ts: 3,
                thinking: None,
                extras: Default::default(),
            }));
            running_call(
                &mut pane,
                "c3",
                "run",
                serde_json::json!({"command": "test"}),
            );
            pane.handle_event(&finished("c3", "run", true, "ok", 1));
            add_assistant_with_call(
                &mut pane,
                "c4",
                "read",
                serde_json::json!({"path": "b.rs"}),
                "ok",
                1,
            );

            let text = screen_text(&mut pane, 100, 20);
            let first = text.find("Activity · 1 read, 1 edit").unwrap();
            let message = text.find("Now checking the result.").unwrap();
            let second = text.find("Activity · 1 run, 1 read").unwrap();
            assert!(first < message && message < second, "{text}");
        }

        #[test]
        fn notices_remain_visible_inside_a_mixed_activity_group() {
            let mut pane = assistant_pane();
            running_call(&mut pane, "c1", "read", serde_json::json!({"path": "a.rs"}));
            pane.handle_event(&finished("c1", "read", true, "ok", 1));
            pane.handle_event(&Event::Error(crate::events::ErrorEvent {
                code: "notice".into(),
                message: "keep this visible".into(),
            }));
            add_assistant_with_call(
                &mut pane,
                "c2",
                "edit",
                serde_json::json!({"path": "a.rs"}),
                "ok",
                1,
            );
            let text = screen_text(&mut pane, 100, 20);
            assert!(text.contains("Activity · 1 read, 1 edit"), "{text}");
            assert!(text.contains("keep this visible"), "{text}");
            pane.toggle_selected();
            let text = screen_text(&mut pane, 100, 20);
            let read = text.find("▶ ✓ read").unwrap();
            let notice = text.find("keep this visible").unwrap();
            let edit = text.find("▶ ✓ edit").unwrap();
            assert!(read < notice && notice < edit, "{text}");
        }

        #[test]
        fn cross_message_group_keeps_thinking_accessible() {
            let mut pane = assistant_pane();
            pane.set_show_thinking(ShowThinking::Collapsed);
            // First message with thinking
            pane.handle_event(&Event::Message(Message {
                role: MessageRole::Assistant,
                content: String::new(),
                tool_calls: None,
                tool_call_id: None,
                ts: 1,
                thinking: Some("thinking about files".to_string()),
                extras: Default::default(),
            }));
            running_call(&mut pane, "c1", "read", serde_json::json!({"path": "a.rs"}));
            pane.handle_event(&finished("c1", "read", true, "content a", 10));
            // Second message with thinking
            pane.handle_event(&Event::Message(Message {
                role: MessageRole::Assistant,
                content: String::new(),
                tool_calls: None,
                tool_call_id: None,
                ts: 2,
                thinking: Some("more thinking".to_string()),
                extras: Default::default(),
            }));
            running_call(
                &mut pane,
                "c2",
                "grep",
                serde_json::json!({"pattern": "TODO"}),
            );
            pane.handle_event(&finished("c2", "grep", true, "match found", 5));

            let text = screen_text(&mut pane, 100, 20);
            assert!(text.contains("Explored · 1 read, 1 grep"), "{text}");
            pane.toggle_selected();
            let text = screen_text(&mut pane, 100, 20);
            assert!(text.contains("thinking"), "{text}");
        }

        #[test]
        fn cross_message_group_toggle_selected_opens_group() {
            let mut pane = assistant_pane();
            pane.set_reduced_motion(true);
            // First assistant message with one read call
            running_call(&mut pane, "c1", "read", serde_json::json!({"path": "a.rs"}));
            pane.handle_event(&finished("c1", "read", true, "content a", 10));
            // Second assistant message with one grep call
            add_assistant_with_call(
                &mut pane,
                "c2",
                "grep",
                serde_json::json!({"pattern": "TODO"}),
                "match found",
                5,
            );
            // Third for cross-group
            add_assistant_with_call(
                &mut pane,
                "c3",
                "glob",
                serde_json::json!({"pattern": "*.rs"}),
                "lib.rs",
                3,
            );

            pane.render(
                RRect::new(0, 0, 100, 20),
                &mut Buffer::empty(RRect::new(0, 0, 100, 20)),
            );
            pane.scroll_to_bottom();

            // Initially collapsed (canonical read, grep, glob order)
            let text = screen_text(&mut pane, 100, 20);
            assert!(
                text.contains("▶ ✓ Explored · 1 read, 1 grep, 1 glob"),
                "{text}"
            );

            // 1. Toggle selected (Enter) - opens the group
            pane.toggle_selected();
            let text = screen_text(&mut pane, 100, 20);
            assert!(text.contains("▼ ✓ Explored"), "{text}");

            // 2. Second Enter expands all calls in the group
            pane.toggle_selected();
            // 3. Third Enter collapses all calls and closes the group again
            pane.toggle_selected();
            let text = screen_text(&mut pane, 100, 20);
            assert!(
                text.contains("▶ ✓ Explored · 1 read, 1 grep, 1 glob"),
                "{text}"
            );
        }

        #[test]
        fn streaming_thinking_inspection_turns_collapse_into_cross_group() {
            let mut pane = ConversationPane::new(Theme::default_dark());
            pane.set_show_thinking(ShowThinking::Collapsed);
            pane.handle_event(&Event::Message(Message {
                role: MessageRole::User,
                content: "inspect src".to_string(),
                tool_calls: None,
                tool_call_id: None,
                ts: 0,
                thinking: None,
                extras: Default::default(),
            }));

            // Turn 1: streamed thinking -> read
            pane.handle_event(&Event::Thinking(crate::events::Thinking {
                content: "let me read a.rs".to_string(),
                ts: 1,
            }));
            pane.handle_event(&Event::Message(Message {
                role: MessageRole::Assistant,
                content: String::new(),
                tool_calls: None,
                tool_call_id: None,
                ts: 1,
                thinking: Some("let me read a.rs".to_string()),
                extras: Default::default(),
            }));
            running_call(&mut pane, "c1", "read", serde_json::json!({"path": "a.rs"}));
            pane.handle_event(&finished("c1", "read", true, "content a", 10));

            // Turn 2: streamed thinking -> grep
            pane.handle_event(&Event::Thinking(crate::events::Thinking {
                content: "now grep for TODO".to_string(),
                ts: 2,
            }));
            pane.handle_event(&Event::Message(Message {
                role: MessageRole::Assistant,
                content: String::new(),
                tool_calls: None,
                tool_call_id: None,
                ts: 2,
                thinking: Some("now grep for TODO".to_string()),
                extras: Default::default(),
            }));
            running_call(
                &mut pane,
                "c2",
                "grep",
                serde_json::json!({"pattern": "TODO"}),
            );
            pane.handle_event(&finished("c2", "grep", true, "match found", 5));

            // Turn 3: final assistant answer
            pane.handle_event(&Event::Message(Message {
                role: MessageRole::Assistant,
                content: "Found one TODO.".to_string(),
                tool_calls: None,
                tool_call_id: None,
                ts: 3,
                thinking: None,
                extras: Default::default(),
            }));

            let text = screen_text(&mut pane, 100, 20);
            assert!(
                text.contains("● │ ▶ ✓ Explored"),
                "missing assistant glyph: {text}"
            );
            assert!(
                text.contains("▶ ✓ Explored · 1 read, 1 grep"),
                "streamed thinking turns should collapse into cross-group: {text}"
            );
            assert!(text.contains("Found one TODO."), "{text}");
        }

        #[test]
        fn calls_within_and_across_messages_share_a_group() {
            let mut pane = assistant_pane();
            // First assistant message with TWO read calls (intra-group)
            running_call(&mut pane, "c1", "read", serde_json::json!({"path": "a.rs"}));
            running_call(&mut pane, "c2", "read", serde_json::json!({"path": "b.rs"}));
            pane.handle_event(&finished("c1", "read", true, "content a", 10));
            pane.handle_event(&finished("c2", "read", true, "content b", 5));
            // Second assistant message with one grep call
            add_assistant_with_call(
                &mut pane,
                "c3",
                "grep",
                serde_json::json!({"pattern": "TODO"}),
                "match found",
                3,
            );
            // Third assistant message with one glob call
            add_assistant_with_call(
                &mut pane,
                "c4",
                "glob",
                serde_json::json!({"pattern": "*.rs"}),
                "lib.rs",
                2,
            );

            let text = screen_text(&mut pane, 100, 20);
            assert_eq!(text.matches("Explored").count(), 1, "{text}");
            assert!(text.contains("2 read, 1 grep, 1 glob"), "{text}");
        }

        #[test]
        fn cross_message_edited_group_forms_from_consecutive_edits() {
            let mut pane = assistant_pane();
            running_call(&mut pane, "c1", "edit", serde_json::json!({"path": "a.rs"}));
            pane.handle_event(&finished("c1", "edit", true, "ok", 10));
            add_assistant_with_call(
                &mut pane,
                "c2",
                "edit",
                serde_json::json!({"path": "b.rs"}),
                "ok",
                5,
            );
            add_assistant_with_call(
                &mut pane,
                "c3",
                "write",
                serde_json::json!({"path": "c.rs"}),
                "ok",
                3,
            );

            let text = screen_text(&mut pane, 100, 20);
            assert!(text.contains("▶ ✓ Edited · 2 edit, 1 write"), "{text}");
            assert!(!text.contains("▶ ✓ edit a.rs"), "{text}");
            assert!(!text.contains("▶ ✓ edit b.rs"), "{text}");
        }

        #[test]
        fn cross_message_ran_group_forms_from_consecutive_runs() {
            let mut pane = assistant_pane();
            running_call(
                &mut pane,
                "c1",
                "run",
                serde_json::json!({"command": "cargo", "args": ["test"]}),
            );
            pane.handle_event(&finished("c1", "run", true, "ok", 100));
            add_assistant_with_call(
                &mut pane,
                "c2",
                "run",
                serde_json::json!({"command": "cargo", "args": ["clippy"]}),
                "ok",
                50,
            );
            add_assistant_with_call(
                &mut pane,
                "c3",
                "run",
                serde_json::json!({"command": "cargo", "args": ["fmt"]}),
                "ok",
                20,
            );

            let text = screen_text(&mut pane, 100, 20);
            assert!(text.contains("▶ ✓ Ran · 3 run"), "{text}");
            assert!(!text.contains("▶ ✓ run cargo test"), "{text}");
        }

        #[test]
        fn cross_message_groups_merge_different_families() {
            let mut pane = ConversationPane::new(Theme::default_dark());
            pane.set_reduced_motion(true);
            pane.handle_event(&Event::Message(Message {
                role: MessageRole::Assistant,
                content: String::new(),
                tool_calls: None,
                tool_call_id: None,
                ts: 1,
                thinking: None,
                extras: Default::default(),
            }));
            running_call(&mut pane, "c1", "edit", serde_json::json!({"path": "a.rs"}));
            pane.handle_event(&finished("c1", "edit", true, "ok", 10));
            add_assistant_with_call(
                &mut pane,
                "c2",
                "run",
                serde_json::json!({"command": "cargo", "args": ["test"]}),
                "ok",
                5,
            );

            let text = screen_text(&mut pane, 100, 20);
            assert!(text.contains("▶ ✓ Activity · 1 edit, 1 run"), "{text}");
        }

        #[test]
        fn streaming_thinking_edit_turns_collapse_into_cross_group() {
            let mut pane = ConversationPane::new(Theme::default_dark());
            pane.set_show_thinking(ShowThinking::Collapsed);
            pane.handle_event(&Event::Message(Message {
                role: MessageRole::User,
                content: "fix the bugs".to_string(),
                tool_calls: None,
                tool_call_id: None,
                ts: 0,
                thinking: None,
                extras: Default::default(),
            }));

            pane.handle_event(&Event::Thinking(crate::events::Thinking {
                content: "edit a.rs".to_string(),
                ts: 1,
            }));
            pane.handle_event(&Event::Message(Message {
                role: MessageRole::Assistant,
                content: String::new(),
                tool_calls: None,
                tool_call_id: None,
                ts: 1,
                thinking: Some("edit a.rs".to_string()),
                extras: Default::default(),
            }));
            running_call(&mut pane, "c1", "edit", serde_json::json!({"path": "a.rs"}));
            pane.handle_event(&finished("c1", "edit", true, "ok", 10));

            pane.handle_event(&Event::Thinking(crate::events::Thinking {
                content: "edit b.rs".to_string(),
                ts: 2,
            }));
            pane.handle_event(&Event::Message(Message {
                role: MessageRole::Assistant,
                content: String::new(),
                tool_calls: None,
                tool_call_id: None,
                ts: 2,
                thinking: Some("edit b.rs".to_string()),
                extras: Default::default(),
            }));
            running_call(&mut pane, "c2", "edit", serde_json::json!({"path": "b.rs"}));
            pane.handle_event(&finished("c2", "edit", true, "ok", 5));

            pane.handle_event(&Event::Message(Message {
                role: MessageRole::Assistant,
                content: "Done.".to_string(),
                tool_calls: None,
                tool_call_id: None,
                ts: 3,
                thinking: None,
                extras: Default::default(),
            }));

            let text = screen_text(&mut pane, 100, 20);
            assert!(
                text.contains("▶ ✓ Edited · 2 edit"),
                "streamed thinking edit turns should collapse: {text}"
            );
            assert!(text.contains("Done."), "{text}");
            assert!(!text.contains("thinking"), "{text}");
        }

        fn drag_select(pane: &mut ConversationPane, from: (u16, u16), to: (u16, u16)) {
            use crate::ui::components::test_util::mouse;
            use crossterm::event::{MouseButton, MouseEventKind};
            pane.handle_mouse(mouse(
                MouseEventKind::Down(MouseButton::Left),
                from.0,
                from.1,
            ));
            pane.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), to.0, to.1));
            pane.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), to.0, to.1));
        }

        #[test]
        fn left_drag_selects_and_right_click_copies_single_line() {
            use crate::ui::components::test_util::mouse;
            use crossterm::event::{MouseButton, MouseEventKind};

            let mut pane = ConversationPane::new(Theme::default_dark());
            pane.handle_event(&Event::Message(Message {
                role: MessageRole::Assistant,
                content: "hello world from okeanos".to_string(),
                tool_calls: None,
                tool_call_id: None,
                ts: 1,
                thinking: None,
                extras: Default::default(),
            }));
            let area = RRect::new(0, 0, 60, 10);
            let mut buf = Buffer::empty(area);
            pane.render(area, &mut buf);

            let row = pane
                .rendered_rows
                .iter()
                .position(|r| r.contains("hello world"))
                .expect("message row");
            let plain = &pane.rendered_rows[row];
            let byte_start = plain.find("world").expect("world");
            let start_col = plain[..byte_start].chars().count();
            let end_col = start_col + "world".chars().count();
            let x0 = pane.text_area.x + display_col_of(plain, start_col) as u16;
            let x1 = pane.text_area.x + display_col_of(plain, end_col) as u16;
            let y = pane.text_area.y + row as u16;

            drag_select(&mut pane, (x0, y), (x1, y));
            assert_eq!(pane.selected_text().as_deref(), Some("world"));

            // Selection renders with SemanticRole::Selection background.
            let mut buf2 = Buffer::empty(area);
            pane.render(area, &mut buf2);
            let sel_bg = pane.theme.color(SemanticRole::Selection);
            assert_eq!(buf2[(x0, y)].bg, sel_bg);
            assert_eq!(buf2[(x1 - 1, y)].bg, sel_bg);

            // Right click copies and clears selection.
            let res = pane.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Right), x0, y));
            assert_eq!(res, ConversationMouse::Copy("world".to_string()));
            assert_eq!(pane.selected_text(), None);

            // Right click with no selection does not copy.
            let res2 = pane.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Right), x0, y));
            assert_eq!(res2, ConversationMouse::Handled);
        }

        #[test]
        fn multi_line_forward_and_backward_drag_selection() {
            use crate::ui::components::test_util::mouse;
            use crossterm::event::{MouseButton, MouseEventKind};

            let mut pane = ConversationPane::new(Theme::default_dark());
            pane.handle_event(&Event::Message(Message {
                role: MessageRole::Assistant,
                content: "alpha beta\n\ngamma delta".to_string(),
                tool_calls: None,
                tool_call_id: None,
                ts: 1,
                thinking: None,
                extras: Default::default(),
            }));
            let area = RRect::new(0, 0, 60, 10);
            let mut buf = Buffer::empty(area);
            pane.render(area, &mut buf);

            let r1 = pane
                .rendered_rows
                .iter()
                .position(|r| r.contains("alpha beta"))
                .expect("row 1");
            let r2 = pane
                .rendered_rows
                .iter()
                .position(|r| r.contains("gamma delta"))
                .expect("row 2");
            let b1 = pane.rendered_rows[r1].find("beta").unwrap();
            let b2 = pane.rendered_rows[r2].find("gamma").unwrap() + "gamma".len();
            let c1 = pane.rendered_rows[r1][..b1].chars().count();
            let c2 = pane.rendered_rows[r2][..b2].chars().count();
            let p1 = (
                pane.text_area.x + display_col_of(&pane.rendered_rows[r1], c1) as u16,
                pane.text_area.y + r1 as u16,
            );
            let p2 = (
                pane.text_area.x + display_col_of(&pane.rendered_rows[r2], c2) as u16,
                pane.text_area.y + r2 as u16,
            );

            // Forward drag
            drag_select(&mut pane, p1, p2);
            let mut expected = String::from(&pane.rendered_rows[r1][b1..]);
            for row in &pane.rendered_rows[r1 + 1..r2] {
                expected.push('\n');
                expected.push_str(row);
            }
            expected.push('\n');
            expected.push_str(&pane.rendered_rows[r2][..b2]);
            assert_eq!(pane.selected_text().as_deref(), Some(expected.as_str()));

            // Backward (upward) drag selects the same text.
            drag_select(&mut pane, p2, p1);
            assert_eq!(
                pane.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Right), p1.0, p1.1)),
                ConversationMouse::Copy(expected)
            );
        }

        #[test]
        fn unicode_wide_chars_map_columns_accurately() {
            let mut pane = ConversationPane::new(Theme::default_dark());
            pane.handle_event(&Event::Message(Message {
                role: MessageRole::Assistant,
                content: "日本語テスト ok".to_string(),
                tool_calls: None,
                tool_call_id: None,
                ts: 1,
                thinking: None,
                extras: Default::default(),
            }));
            let area = RRect::new(0, 0, 60, 10);
            let mut buf = Buffer::empty(area);
            pane.render(area, &mut buf);

            let row = pane
                .rendered_rows
                .iter()
                .position(|r| r.contains("日本語テスト"))
                .expect("cjk row");
            let plain = &pane.rendered_rows[row];
            let c0 = plain.chars().position(|c| c == '日').unwrap();
            let x0 = pane.text_area.x + display_col_of(plain, c0) as u16;
            let x1 = pane.text_area.x + display_col_of(plain, c0 + 3) as u16;
            let y = pane.text_area.y + row as u16;

            drag_select(&mut pane, (x0, y), (x1, y));
            assert_eq!(pane.selected_text().as_deref(), Some("日本語"));
        }

        #[test]
        fn dragging_across_tool_header_selects_without_toggling() {
            let mut pane = assistant_pane();
            running_call(&mut pane, "c1", "read", serde_json::json!({"path": "a.rs"}));
            pane.handle_event(&finished("c1", "read", true, "secret body line", 10));

            let area = RRect::new(0, 0, 80, 12);
            let mut buf = Buffer::empty(area);
            pane.render(area, &mut buf);

            let row = pane
                .rendered_rows
                .iter()
                .position(|r| r.contains("read"))
                .expect("tool header row");
            let y = pane.text_area.y + row as u16;
            let tx = pane.text_area.x;
            drag_select(&mut pane, (tx + 2, y), (tx + 12, y));
            assert!(pane.selected_text().is_some());

            // Tool body should remain collapsed because it was a drag, not a click.
            let text = screen_text(&mut pane, 80, 12);
            assert!(!text.contains("secret body line"), "{text}");
        }
    }
}
