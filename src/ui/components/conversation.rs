//! Conversation pane component — vertical message list with streaming token render.
//!
//! Per tui-design.md §5.1, §5.2:
//! - User messages left-aligned with `user` chip
//! - Assistant messages with `assistant` chip and streaming token render
//! - Tool results indented under assistant turn, collapsed by default
//! - Newest message at bottom; autoscroll follows stream unless user scrolls up
//! - Typewriter cursor blink; typing indicator (three pulsing dots) while model thinking

use super::ListHits;
use crate::events::{Event, Message, MessageRole, ToolCall, ToolCallStatus, ToolResult};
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
}

/// A tool call being rendered.
#[derive(Debug, Clone)]
pub struct RenderedToolCall {
    pub call: ToolCall,
    pub status: ToolCallStatus,
    pub expanded: bool,
}

/// A tool result being rendered.
#[derive(Debug, Clone)]
pub struct RenderedToolResult {
    pub result: ToolResult,
    pub expanded: bool,
}

/// `(line within the message, is_call, index)` of a tool call/result header.
type HeaderLine = (usize, bool, usize);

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
    auto_scroll: bool,
    typing_indicator: bool,
    typing_frame: usize,
    spinner_frame: usize,
    last_typing_tick: Instant,
    theme: Arc<Theme>,
    reduced_motion: bool,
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
            auto_scroll: true,
            typing_indicator: false,
            typing_frame: 0,
            spinner_frame: 0,
            last_typing_tick: Instant::now(),
            theme,
            reduced_motion,
            #[cfg(feature = "markdown")]
            render_mode: RenderMode::Auto,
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
            Event::ToolCall(call) => self.add_or_update_tool_call(call.clone()),
            Event::ToolResult(result) => self.add_tool_result(result.clone()),
            Event::Log(log) if log.level == crate::events::LogLevel::Info => {
                // Could add system messages to conversation
            }
            _ => {}
        }
    }

    /// Add a new message to the conversation.
    fn add_message(&mut self, message: Message) {
        let rendered = RenderedMessage {
            message,
            tool_calls: Vec::new(),
            tool_results: Vec::new(),
            is_streaming: false,
            stream_cursor_pos: 0,
            last_update: Instant::now(),
        };

        self.messages.push_back(rendered);
        if self.messages.len() > MAX_MESSAGES {
            self.messages.pop_front();
        }

        if self.auto_scroll {
            self.scroll_to_bottom();
        }
    }

    /// Append a streaming token delta to the last assistant message.
    fn append_token(&mut self, delta: &str) {
        if let Some(last) = self.messages.back_mut()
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
        if let Some(last) = self.messages.back_mut()
            && last.message.role == MessageRole::Assistant
        {
            // Find existing tool call or add new
            if let Some(existing) = last.tool_calls.iter_mut().find(|tc| tc.call.id == call.id) {
                existing.call = call.clone();
                existing.status = call.status;
            } else {
                last.tool_calls.push(RenderedToolCall {
                    call,
                    status: ToolCallStatus::Pending,
                    expanded: false,
                });
            }
            last.last_update = Instant::now();
        }
    }

    /// Add a tool result.
    fn add_tool_result(&mut self, result: ToolResult) {
        if let Some(last) = self.messages.back_mut()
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
                            .map(|&(_, is_call, item)| (is_call, item))
                    });
                    if let Some((is_call, item)) = header {
                        self.toggle_expand(idx, is_call, item);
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
        let mut lines = Vec::new();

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

                    let mut spans = chip_spans;
                    spans.push(Span::styled(
                        before,
                        self.theme.style(SemanticRole::CanvasFg),
                    ));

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

                    lines.push(Line::from(spans));
                } else {
                    // Non-streaming: render with markdown if enabled
                    #[cfg(feature = "markdown")]
                    {
                        let markdown_lines = render_markdown(
                            &msg.message.content,
                            &self.theme,
                            width as u16,
                            self.render_mode,
                        );
                        // Prepend chip to first line
                        if let Some(first_line) = markdown_lines.first() {
                            let mut chip_spans_with_content = chip_spans.clone();
                            chip_spans_with_content.extend(first_line.spans.iter().cloned());
                            lines.push(Line::from(chip_spans_with_content));
                        }
                        // Add remaining lines
                        for line in markdown_lines.iter().skip(1) {
                            lines.push(line.clone());
                        }
                    }
                    #[cfg(not(feature = "markdown"))]
                    {
                        let mut spans = chip_spans;
                        spans.push(Span::styled(
                            msg.message.content.clone(),
                            self.theme.style(SemanticRole::CanvasFg),
                        ));
                        lines.push(Line::from(spans));
                    }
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
        let mut headers = Vec::new();
        for (tc_idx, tc) in msg.tool_calls.iter().enumerate() {
            headers.push((lines.len(), true, tc_idx));
            lines.extend(wrap_block(
                self.render_tool_call(idx, tc_idx, tc),
                width,
                false,
            ));
        }

        // Tool results
        for (tr_idx, tr) in msg.tool_results.iter().enumerate() {
            headers.push((lines.len(), false, tr_idx));
            lines.extend(wrap_block(
                self.render_tool_result(idx, tr_idx, tr),
                width,
                false,
            ));
        }

        // Truncate if too many lines
        if lines.len() > MAX_MESSAGE_LINES {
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

        lines.push(Line::from(vec![
            Span::raw(indent),
            Span::styled(expand_glyph, self.theme.style(SemanticRole::CanvasMuted)),
            Span::raw(" "),
            Span::styled(status_glyph, self.theme.style(status_role)),
            Span::raw(" "),
            Span::styled(tc.call.name.clone(), self.chip_style(SemanticRole::Tool)),
            Span::raw(" "),
            Span::styled(
                format!("({})", tc.call.id),
                self.theme.style(SemanticRole::CanvasMuted),
            ),
        ]));

        if expanded {
            // Show arguments as JSON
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
}
