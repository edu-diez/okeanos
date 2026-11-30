//! Input composer component — multi-line text area per tui-design.md §5.9.
//!
//! Multi-line editing, Enter to submit, Shift+Enter for newline,
//! Ctrl+C to cancel in-flight turn, Ctrl+D to exit.
//! Slash commands inline: a lone `/word` (`/undo`, `/redo`, `/help`, `/provider`, …) runs the
//! command instead of being sent to the model.

use crate::ui::components::command_palette::CommandAction;
use crate::ui::theme::{SemanticRole, Theme};
use ratatui::{
    buffer::Buffer,
    layout::{Constraint, Direction, Layout, Rect as RRect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Widget},
};
use std::sync::Arc;
use tokio::sync::mpsc;
use unicode_width::UnicodeWidthChar;

/// Result of a mouse event sent to the composer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComposerMouse {
    /// Not for the composer (outside it, and no drag in progress).
    Ignored,
    /// Consumed; nothing more to do.
    Handled,
    /// Right click with a selection: copy this text to the clipboard.
    Copy(String),
    /// Right click without a selection: paste the clipboard contents.
    Paste,
}

/// Keys closer together than this are treated as a paste, not typing.
const PASTE_BURST: std::time::Duration = std::time::Duration::from_millis(20);

/// A position in the text: (line, char column).
type Pos = (usize, usize);

/// Byte offset of char column `col` in `line` (end of line if past it).
fn byte_at(line: &str, col: usize) -> usize {
    line.char_indices().nth(col).map_or(line.len(), |(i, _)| i)
}

/// Input composer state.
#[derive(Debug)]
pub struct InputComposer {
    lines: Vec<String>,
    /// Cursor line index.
    cursor_line: usize,
    /// Cursor position as a char (not byte) index within the line.
    cursor_col: usize,
    /// Fixed end of the selection; the other end is the cursor.
    selection_anchor: Option<Pos>,
    /// A left-button drag that started in the composer is in progress.
    dragging: bool,
    /// When the previous key was handled, for paste-burst detection.
    last_key_at: Option<std::time::Instant>,
    /// Whole composer and text-area rects from the last render, for mouse hit-testing.
    area: RRect,
    text_area: RRect,
    theme: Arc<Theme>,
    reduced_motion: bool,
    visible: bool,
    disabled: bool, // During in-flight turn
    status: ComposerStatus,
    on_submit: Option<mpsc::Sender<String>>,
    on_command: Option<mpsc::Sender<CommandAction>>,
    /// Submitted prompts and commands, oldest first (this session).
    history: Vec<String>,
    /// Entry being shown while browsing with Up/Down; `None` when editing a fresh prompt.
    history_pos: Option<usize>,
    /// What was typed before browsing started, restored when Down passes the newest entry.
    history_draft: String,
    placeholder: String,
    show_key_hints: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComposerStatus {
    Ready,
    Running,
    Cancelled,
    Error(String),
}

impl InputComposer {
    pub fn new(theme: Arc<Theme>) -> Self {
        let reduced_motion = theme.reduced_motion.enabled;
        Self {
            lines: vec![String::new()],
            cursor_line: 0,
            cursor_col: 0,
            selection_anchor: None,
            dragging: false,
            last_key_at: None,
            area: RRect::default(),
            text_area: RRect::default(),
            theme,
            reduced_motion,
            visible: true,
            disabled: false,
            status: ComposerStatus::Ready,
            on_submit: None,
            on_command: None,
            history: Vec::new(),
            history_pos: None,
            history_draft: String::new(),
            placeholder: "Describe what you want to do…".to_string(),
            show_key_hints: true,
        }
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

    /// Set the callback for when a prompt is submitted.
    pub fn on_submit(&mut self, tx: mpsc::Sender<String>) {
        self.on_submit = Some(tx);
    }

    /// Set the channel that receives `/commands` typed into the composer.
    pub fn on_command(&mut self, tx: mpsc::Sender<CommandAction>) {
        self.on_command = Some(tx);
    }

    /// Set the placeholder text.
    pub fn set_placeholder(&mut self, placeholder: String) {
        self.placeholder = placeholder;
    }

    /// Show/hide the composer.
    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
    }

    /// Check if visible.
    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// Set max width for layout calculations.
    pub fn set_max_width(&mut self, _width: u16) {
        // Could be used for placeholder truncation or other layout adjustments
    }

    /// Update animation tick (for cursor blink).
    pub fn tick(&mut self) {
        // Cursor blink is handled in render using Instant::now()
        // This method exists for consistency with other components
    }

    /// Handle events from the event stream.
    pub fn handle_event(&mut self, _event: &crate::events::Event) {
        // Could handle events like Token to update streaming status
    }

    /// Disable/enable the composer (during in-flight turn).
    pub fn set_disabled(&mut self, disabled: bool) {
        self.disabled = disabled;
        if disabled {
            self.status = ComposerStatus::Running;
        } else {
            self.status = ComposerStatus::Ready;
        }
    }

    /// Check if disabled.
    pub fn is_disabled(&self) -> bool {
        self.disabled
    }

    /// Set error status.
    pub fn set_error(&mut self, error: String) {
        self.status = ComposerStatus::Error(error);
        self.disabled = false;
    }

    /// Get the current input as a single string.
    pub fn get_input(&self) -> String {
        self.lines.join("\n")
    }

    /// Record a submitted prompt for Up/Down recall (consecutive duplicates collapse).
    fn remember(&mut self, input: &str) {
        if self.history.last().map(String::as_str) != Some(input) {
            self.history.push(input.to_string());
        }
        self.history_pos = None;
        self.history_draft.clear();
    }

    /// Replace the input with `text`, cursor at the end.
    fn set_text(&mut self, text: &str) {
        self.lines = text.split('\n').map(str::to_string).collect();
        self.cursor_line = self.lines.len() - 1;
        self.cursor_col = self.line_len(self.cursor_line);
        self.selection_anchor = None;
        self.dragging = false;
    }

    /// Up on the first line: show the previous prompt. Returns false when there is
    /// nothing to recall or the cursor isn't on the first line (the caller moves it).
    fn history_older(&mut self) -> bool {
        if self.cursor_line != 0 || self.history.is_empty() {
            return false;
        }
        let pos = match self.history_pos {
            None => {
                self.history_draft = self.get_input();
                self.history.len() - 1
            }
            Some(0) => return true,
            Some(p) => p - 1,
        };
        self.history_pos = Some(pos);
        let entry = self.history[pos].clone();
        self.set_text(&entry);
        true
    }

    /// Down on the last line while browsing: the next prompt, then the draft again.
    fn history_newer(&mut self) -> bool {
        let Some(pos) = self.history_pos else {
            return false;
        };
        if self.cursor_line + 1 < self.lines.len() {
            return false;
        }
        if pos + 1 < self.history.len() {
            self.history_pos = Some(pos + 1);
            let entry = self.history[pos + 1].clone();
            self.set_text(&entry);
        } else {
            self.history_pos = None;
            let draft = std::mem::take(&mut self.history_draft);
            self.set_text(&draft);
        }
        true
    }

    /// Clear the input.
    pub fn clear(&mut self) {
        self.history_pos = None;
        self.lines = vec![String::new()];
        self.cursor_line = 0;
        self.cursor_col = 0;
        self.selection_anchor = None;
        self.dragging = false;
    }

    /// Handle keyboard input.
    /// Returns true if the key was handled.
    pub fn handle_key(&mut self, key: crossterm::event::KeyEvent) -> bool {
        self.handle_key_at(key, std::time::Instant::now())
    }

    /// `handle_key` with an explicit clock. Where the terminal can't bracket pastes
    /// (Windows consoles) a paste arrives as keystrokes in a tight burst, so an Enter
    /// right after another key is a pasted newline rather than a submit.
    fn handle_key_at(&mut self, key: crossterm::event::KeyEvent, now: std::time::Instant) -> bool {
        if !self.visible || self.disabled {
            return false;
        }
        let in_paste_burst = self
            .last_key_at
            .is_some_and(|t| now.duration_since(t) < PASTE_BURST);
        self.last_key_at = Some(now);

        use crossterm::event::{KeyCode, KeyModifiers};

        match key.code {
            KeyCode::Enter => {
                if key.modifiers.contains(KeyModifiers::SHIFT) || in_paste_burst {
                    // Shift+Enter (or a pasted line break): newline
                    self.insert_newline();
                    true
                } else {
                    // Enter: submit
                    self.submit();
                    true
                }
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                // Ctrl+C: cancel in-flight turn or clear input
                if self.status == ComposerStatus::Running {
                    self.status = ComposerStatus::Cancelled;
                    // Emit a cancel event through the channel if needed
                } else {
                    self.clear();
                }
                true
            }
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                // Ctrl+D: exit (handled by main loop)
                false // Let main loop handle exit
            }
            KeyCode::Backspace => {
                self.handle_backspace();
                true
            }
            KeyCode::Delete => {
                self.handle_delete();
                true
            }
            KeyCode::Left => {
                self.move_cursor_left();
                true
            }
            KeyCode::Right => {
                self.move_cursor_right();
                true
            }
            KeyCode::Up => {
                if !(key.modifiers.is_empty() && self.history_older()) {
                    self.move_cursor_up();
                }
                true
            }
            KeyCode::Down => {
                if !(key.modifiers.is_empty() && self.history_newer()) {
                    self.move_cursor_down();
                }
                true
            }
            KeyCode::Home => {
                self.selection_anchor = None;
                self.cursor_col = 0;
                true
            }
            KeyCode::End => {
                self.selection_anchor = None;
                self.cursor_col = self.line_len(self.cursor_line);
                true
            }
            KeyCode::Tab => {
                // Insert 2 spaces for tab
                self.insert_text("  ");
                true
            }
            KeyCode::Char(c) => {
                self.insert_text(&c.to_string());
                true
            }
            KeyCode::PageUp | KeyCode::PageDown => {
                // Not ours: the app scrolls the conversation.
                false
            }
            _ => false,
        }
    }

    fn line_len(&self, idx: usize) -> usize {
        self.lines.get(idx).map_or(0, |l| l.chars().count())
    }

    fn insert_text(&mut self, text: &str) {
        self.delete_selection();
        if let Some(line) = self.lines.get_mut(self.cursor_line) {
            line.insert_str(byte_at(line, self.cursor_col), text);
            self.cursor_col += text.chars().count();
        }
    }

    fn insert_newline(&mut self) {
        self.delete_selection();
        if let Some(line) = self.lines.get_mut(self.cursor_line) {
            let new_line = line.split_off(byte_at(line, self.cursor_col));
            self.lines.insert(self.cursor_line + 1, new_line);
            self.cursor_line += 1;
            self.cursor_col = 0;
        }
    }

    /// Insert pasted text at the cursor, replacing any selection. Line endings are
    /// normalized, tabs become two spaces and other control characters are dropped.
    pub fn paste(&mut self, text: &str) {
        let text: String = text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .chars()
            .flat_map(|c| match c {
                '\t' => vec![' ', ' '],
                c if c.is_control() && c != '\n' => Vec::new(),
                c => vec![c],
            })
            .collect();
        if text.is_empty() {
            return;
        }
        self.delete_selection();

        let mut parts = text.split('\n');
        let first = parts.next().unwrap_or_default();
        let line = &mut self.lines[self.cursor_line];
        let tail = line.split_off(byte_at(line, self.cursor_col));
        line.push_str(first);

        let mut last_line = self.cursor_line;
        let mut col = self.cursor_col + first.chars().count();
        for part in parts {
            last_line += 1;
            self.lines.insert(last_line, part.to_string());
            col = part.chars().count();
        }
        self.lines[last_line].push_str(&tail);
        self.cursor_line = last_line;
        self.cursor_col = col;
    }

    /// Selection as an ordered `(start, end)` range; `None` if empty.
    fn selection_range(&self) -> Option<(Pos, Pos)> {
        let anchor = self.selection_anchor?;
        let cursor = (self.cursor_line, self.cursor_col);
        match anchor.cmp(&cursor) {
            std::cmp::Ordering::Less => Some((anchor, cursor)),
            std::cmp::Ordering::Greater => Some((cursor, anchor)),
            std::cmp::Ordering::Equal => None,
        }
    }

    /// The selected text, with lines joined by `\n`.
    pub fn selected_text(&self) -> Option<String> {
        let ((start_line, start_col), (end_line, end_col)) = self.selection_range()?;
        let mut out = String::new();
        for (idx, line) in self
            .lines
            .iter()
            .enumerate()
            .take(end_line + 1)
            .skip(start_line)
        {
            let from = if idx == start_line {
                byte_at(line, start_col)
            } else {
                0
            };
            let to = if idx == end_line {
                byte_at(line, end_col)
            } else {
                line.len()
            };
            out.push_str(&line[from..to]);
            if idx != end_line {
                out.push('\n');
            }
        }
        Some(out)
    }

    /// Remove the selected text and put the cursor at its start. Returns whether
    /// anything was removed.
    fn delete_selection(&mut self) -> bool {
        let Some(((start_line, start_col), (end_line, end_col))) = self.selection_range() else {
            self.selection_anchor = None;
            return false;
        };
        let tail = self.lines[end_line][byte_at(&self.lines[end_line], end_col)..].to_string();
        let head = &mut self.lines[start_line];
        head.truncate(byte_at(head, start_col));
        head.push_str(&tail);
        self.lines.drain(start_line + 1..=end_line);
        self.cursor_line = start_line;
        self.cursor_col = start_col;
        self.selection_anchor = None;
        true
    }

    fn handle_backspace(&mut self) {
        if self.delete_selection() {
            return;
        }
        if self.cursor_col > 0 {
            if let Some(line) = self.lines.get_mut(self.cursor_line) {
                let end = byte_at(line, self.cursor_col);
                let start = byte_at(line, self.cursor_col - 1);
                line.drain(start..end);
                self.cursor_col -= 1;
            }
        } else if self.cursor_line > 0 {
            // Merge with previous line
            let current_line = self.lines.remove(self.cursor_line);
            self.cursor_line -= 1;
            self.cursor_col = self.line_len(self.cursor_line);
            self.lines[self.cursor_line].push_str(&current_line);
        }
    }

    fn handle_delete(&mut self) {
        if self.delete_selection() || self.cursor_line >= self.lines.len() {
            return;
        }
        if self.cursor_col < self.line_len(self.cursor_line) {
            // Delete character at cursor
            let line = &mut self.lines[self.cursor_line];
            let start = byte_at(line, self.cursor_col);
            let end = byte_at(line, self.cursor_col + 1);
            line.drain(start..end);
        } else if self.cursor_line + 1 < self.lines.len() {
            // Merge with next line
            let next_line = self.lines.remove(self.cursor_line + 1);
            self.lines[self.cursor_line].push_str(&next_line);
        }
    }

    fn move_cursor_left(&mut self) {
        self.selection_anchor = None;
        if self.cursor_col > 0 {
            self.cursor_col -= 1;
        } else if self.cursor_line > 0 {
            self.cursor_line -= 1;
            self.cursor_col = self.line_len(self.cursor_line);
        }
    }

    fn move_cursor_right(&mut self) {
        self.selection_anchor = None;
        if self.cursor_col < self.line_len(self.cursor_line) {
            self.cursor_col += 1;
        } else if self.cursor_line + 1 < self.lines.len() {
            self.cursor_line += 1;
            self.cursor_col = 0;
        }
    }

    fn move_cursor_up(&mut self) {
        self.selection_anchor = None;
        if self.cursor_line > 0 {
            self.cursor_line -= 1;
            self.cursor_col = self.cursor_col.min(self.line_len(self.cursor_line));
        }
    }

    fn move_cursor_down(&mut self) {
        self.selection_anchor = None;
        if self.cursor_line + 1 < self.lines.len() {
            self.cursor_line += 1;
            self.cursor_col = self.cursor_col.min(self.line_len(self.cursor_line));
        }
    }

    /// Map a screen cell to a text position. Rows below the text clamp to the last line
    /// and columns past a line's end to its end, so a drag can leave the composer.
    fn position_at(&self, column: u16, row: u16) -> Pos {
        let area = self.text_area;
        let row = row.clamp(area.y, area.y + area.height.saturating_sub(1));
        let visible = (area.height as usize).clamp(1, self.lines.len());
        let line = ((row - area.y) as usize).min(visible - 1);

        let target = column.saturating_sub(area.x) as usize;
        let mut x = 0;
        for (col, ch) in self.lines[line].chars().enumerate() {
            x += ch.width().unwrap_or(0);
            if target < x {
                return (line, col);
            }
        }
        (line, self.line_len(line))
    }

    /// Handle a mouse event. Left click places the cursor, left drag selects, and right
    /// click copies the selection or, with none, asks for a paste.
    pub fn handle_mouse(&mut self, mouse: crossterm::event::MouseEvent) -> ComposerMouse {
        use crossterm::event::{MouseButton, MouseEventKind};
        if !self.visible {
            return ComposerMouse::Ignored;
        }
        let inside = super::rect_contains(self.area, mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::Down(_) if !inside => ComposerMouse::Ignored,
            MouseEventKind::Down(_) if self.disabled => ComposerMouse::Handled,
            MouseEventKind::Down(MouseButton::Left) => {
                if super::rect_contains(self.text_area, mouse.column, mouse.row) {
                    (self.cursor_line, self.cursor_col) = self.position_at(mouse.column, mouse.row);
                    self.selection_anchor = Some((self.cursor_line, self.cursor_col));
                    self.dragging = true;
                }
                ComposerMouse::Handled
            }
            MouseEventKind::Drag(MouseButton::Left) if self.dragging => {
                (self.cursor_line, self.cursor_col) = self.position_at(mouse.column, mouse.row);
                ComposerMouse::Handled
            }
            MouseEventKind::Up(MouseButton::Left) if self.dragging => {
                self.dragging = false;
                ComposerMouse::Handled
            }
            MouseEventKind::Down(MouseButton::Right) => match self.selected_text() {
                Some(text) => {
                    self.selection_anchor = None;
                    ComposerMouse::Copy(text)
                }
                None => ComposerMouse::Paste,
            },
            // Swallow the rest of a click inside the composer; wheel and hover fall through.
            MouseEventKind::Up(_) | MouseEventKind::Drag(_) if inside => ComposerMouse::Handled,
            _ => ComposerMouse::Ignored,
        }
    }

    fn submit(&mut self) {
        let input = self.get_input().trim().to_string();
        if !input.is_empty() {
            self.remember(&input);
        }
        // A lone `/word` is a command, not a prompt; paths and longer text still go to the model.
        let looks_like_command = input.len() > 1
            && input.starts_with('/')
            && !input[1..].contains(|c: char| c.is_whitespace() || c == '/');
        if looks_like_command && self.on_command.is_some() {
            match CommandAction::parse(&input) {
                Some(action) => {
                    if let Some(tx) = &self.on_command {
                        let _ = tx.try_send(action);
                    }
                    self.clear();
                }
                None => self.set_error(format!(
                    "Unknown command {input}; press Ctrl+P to list commands"
                )),
            }
            return;
        }
        if !input.is_empty() {
            if let Some(tx) = &self.on_submit {
                let _ = tx.try_send(input.clone());
            }
            self.clear();
        }
    }

    /// Get the height needed for the composer: 1-10 text lines, a key-hint row and borders.
    pub fn required_height(&self) -> u16 {
        let content_height = self.lines.len().clamp(1, 10) as u16;
        content_height + 1 + 2
    }

    /// Build the styled spans of one text line. The cursor is drawn over the character it
    /// is on (or a blank cell at the end of the line) so it never shifts the text, which
    /// keeps screen columns and text columns aligned for the mouse.
    fn line_spans(&self, idx: usize, line: &str) -> Vec<Span<'static>> {
        let base = self.theme.style(SemanticRole::CanvasFg);
        let selected = base.bg(self.theme.color(SemanticRole::CanvasBorder));
        let cursor_modifier = if self.reduced_motion {
            Modifier::REVERSED
        } else {
            Modifier::REVERSED | Modifier::SLOW_BLINK
        };
        let selection = self.selection_range();
        let show_cursor = !self.disabled && idx == self.cursor_line;

        let mut spans = Vec::new();
        let mut run = String::new();
        let mut run_style = base;
        // One cell per char plus a trailing one standing for the newline / end of line.
        for (col, ch) in line.chars().map(Some).chain([None]).enumerate() {
            let is_cursor = show_cursor && col == self.cursor_col;
            let in_selection =
                selection.is_some_and(|(start, end)| (start..end).contains(&(idx, col)));
            if ch.is_none() && !is_cursor && !in_selection {
                break;
            }
            let mut style: Style = if in_selection { selected } else { base };
            if is_cursor {
                style = style.add_modifier(cursor_modifier);
            }
            if style != run_style && !run.is_empty() {
                spans.push(Span::styled(std::mem::take(&mut run), run_style));
            }
            run_style = style;
            run.push(ch.unwrap_or(' '));
        }
        if !run.is_empty() {
            spans.push(Span::styled(run, run_style));
        }
        spans
    }

    /// Render the input composer.
    pub fn render(&mut self, area: RRect, buf: &mut Buffer) {
        if !self.visible {
            self.area = RRect::default();
            self.text_area = RRect::default();
            return;
        }

        let block = Block::default()
            .title(" Input ")
            .title_style(self.theme.title_style())
            .borders(Borders::ALL)
            .border_style(if self.disabled {
                self.theme.style(SemanticRole::Warn)
            } else {
                self.theme.style(SemanticRole::CanvasBorder)
            })
            .style(self.theme.style(SemanticRole::CanvasBg));

        let inner = block.inner(area);
        block.render(area, buf);

        // Layout: input text + hints at bottom-right
        let layout = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(1),
                Constraint::Length(1), // hints
            ])
            .split(inner);
        self.area = area;
        self.text_area = layout[0];

        // Build the input text with cursor and selection
        let mut display_lines: Vec<Line> = self
            .lines
            .iter()
            .enumerate()
            .take(layout[0].height as usize)
            .map(|(idx, line)| Line::from(self.line_spans(idx, line)))
            .collect();

        // Show placeholder after the cursor if empty
        if self.lines.len() == 1
            && self.lines[0].is_empty()
            && !self.disabled
            && let Some(first) = display_lines.first_mut()
        {
            first.spans.push(Span::styled(
                self.placeholder.clone(),
                self.theme.style(SemanticRole::CanvasMuted),
            ));
        }

        // Build key hints
        let hints = if self.show_key_hints && !self.disabled {
            match self.status {
                ComposerStatus::Ready => {
                    " Enter: send · Shift+Enter: newline · Ctrl+P: commands · Ctrl+D: exit "
                }
                ComposerStatus::Running => " Running… Ctrl+C to cancel ",
                ComposerStatus::Cancelled => " Cancelled ",
                ComposerStatus::Error(_) => " Error ",
            }
        } else {
            ""
        };

        if inner.height > 1 {
            Paragraph::new(display_lines)
                .style(self.theme.style(SemanticRole::CanvasBg))
                .render(layout[0], buf);

            if !hints.is_empty() {
                let hints_line = Line::from(vec![Span::styled(
                    hints,
                    self.theme.style(SemanticRole::CanvasMuted),
                )]);
                Paragraph::new(hints_line)
                    .alignment(ratatui::layout::Alignment::Right)
                    .render(layout[1], buf);
            }
        }
    }
}

impl Default for InputComposer {
    fn default() -> Self {
        Self::new(Theme::default_dark())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn test_theme() -> Arc<Theme> {
        Theme::default_dark()
    }

    #[test]
    fn test_composer_new() {
        let composer = InputComposer::new(test_theme());
        assert!(composer.is_visible());
        assert!(!composer.is_disabled());
        assert_eq!(composer.get_input(), "");
    }

    #[test]
    fn test_insert_text() {
        let mut composer = InputComposer::new(test_theme());
        composer.insert_text("hello");
        assert_eq!(composer.get_input(), "hello");
        assert_eq!(composer.cursor_col, 5);
    }

    #[test]
    fn test_newline() {
        let mut composer = InputComposer::new(test_theme());
        composer.insert_text("line1");
        composer.insert_newline();
        composer.insert_text("line2");
        assert_eq!(composer.get_input(), "line1\nline2");
        assert_eq!(composer.cursor_line, 1);
        assert_eq!(composer.cursor_col, 5);
    }

    #[test]
    fn test_backspace() {
        let mut composer = InputComposer::new(test_theme());
        composer.insert_text("hello");
        composer.handle_backspace();
        assert_eq!(composer.get_input(), "hell");
        assert_eq!(composer.cursor_col, 4);
    }

    #[test]
    fn test_backspace_merge_lines() {
        let mut composer = InputComposer::new(test_theme());
        composer.insert_text("line1");
        composer.insert_newline();
        composer.insert_text("line2");
        // Move cursor to start of line2
        composer.cursor_col = 0;
        composer.handle_backspace(); // At start of line2, should merge
        assert_eq!(composer.get_input(), "line1line2");
        assert_eq!(composer.cursor_line, 0);
    }

    #[test]
    fn test_cursor_movement() {
        let mut composer = InputComposer::new(test_theme());
        composer.insert_text("hello");
        composer.move_cursor_left();
        assert_eq!(composer.cursor_col, 4);
        composer.move_cursor_left();
        assert_eq!(composer.cursor_col, 3);
        composer.move_cursor_right();
        assert_eq!(composer.cursor_col, 4);
        composer.move_cursor_right();
        assert_eq!(composer.cursor_col, 5); // End of line
    }

    #[test]
    fn test_clear() {
        let mut composer = InputComposer::new(test_theme());
        composer.insert_text("hello");
        composer.clear();
        assert_eq!(composer.get_input(), "");
        assert_eq!(composer.cursor_line, 0);
        assert_eq!(composer.cursor_col, 0);
    }

    #[test]
    fn test_disabled_state() {
        let mut composer = InputComposer::new(test_theme());
        composer.set_disabled(true);
        assert!(composer.is_disabled());
        assert_eq!(composer.status, ComposerStatus::Running);
        composer.set_disabled(false);
        assert!(!composer.is_disabled());
        assert_eq!(composer.status, ComposerStatus::Ready);
    }

    #[test]
    fn test_enter_in_key_burst_is_newline_not_submit() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use std::time::{Duration, Instant};
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let mut composer = InputComposer::new(test_theme());
        let (tx, mut rx) = mpsc::channel(1);
        composer.on_submit(tx);

        // A multi-line paste on a terminal without bracketed paste: keys microseconds apart.
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        composer.handle_key_at(key(KeyCode::Char('a')), at(0));
        composer.handle_key_at(key(KeyCode::Enter), at(1));
        composer.handle_key_at(key(KeyCode::Char('b')), at(2));
        assert_eq!(composer.get_input(), "a\nb");
        assert!(rx.try_recv().is_err());

        // A deliberate Enter after a pause submits.
        composer.handle_key_at(key(KeyCode::Enter), at(500));
        assert_eq!(rx.try_recv().unwrap(), "a\nb");
    }

    #[test]
    fn up_and_down_recall_prompts_and_restore_the_draft() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut composer = InputComposer::new(test_theme());
        let (tx, _rx) = mpsc::channel(8);
        composer.on_submit(tx);
        for prompt in ["first", "second"] {
            composer.insert_text(prompt);
            composer.submit();
        }
        composer.insert_text("draft");

        let press =
            |c: &mut InputComposer, code| c.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        press(&mut composer, KeyCode::Up);
        assert_eq!(composer.get_input(), "second");
        press(&mut composer, KeyCode::Up);
        assert_eq!(composer.get_input(), "first");
        press(&mut composer, KeyCode::Up); // oldest: stays
        assert_eq!(composer.get_input(), "first");
        press(&mut composer, KeyCode::Down);
        assert_eq!(composer.get_input(), "second");
        press(&mut composer, KeyCode::Down);
        assert_eq!(composer.get_input(), "draft");
        // Nothing to browse: Down just moves the cursor.
        press(&mut composer, KeyCode::Down);
        assert_eq!(composer.get_input(), "draft");
    }

    #[test]
    fn up_moves_within_a_multiline_prompt_before_recalling() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let mut composer = InputComposer::new(test_theme());
        let (tx, _rx) = mpsc::channel(8);
        composer.on_submit(tx);
        composer.insert_text("old");
        composer.submit();
        composer.insert_text("a");
        composer.insert_newline();
        composer.insert_text("b");

        composer.handle_key(key(KeyCode::Up));
        assert_eq!(composer.get_input(), "a\nb");
        assert_eq!(composer.cursor_line, 0);
        composer.handle_key(key(KeyCode::Up));
        assert_eq!(composer.get_input(), "old");
    }

    #[test]
    fn test_submit_callback() {
        let mut composer = InputComposer::new(test_theme());
        let (tx, mut rx) = mpsc::channel(1);
        composer.on_submit(tx);
        composer.insert_text("test prompt");
        composer.submit();
        assert_eq!(composer.get_input(), "");
        let received = rx.try_recv().unwrap();
        assert_eq!(received, "test prompt");
    }

    #[test]
    fn test_slash_command_runs_instead_of_prompt() {
        let mut composer = InputComposer::new(test_theme());
        let (tx, mut rx) = mpsc::channel(4);
        let (cmd_tx, mut cmd_rx) = mpsc::channel(4);
        composer.on_submit(tx);
        composer.on_command(cmd_tx);

        composer.insert_text("/undo");
        composer.submit();
        assert_eq!(cmd_rx.try_recv().unwrap(), CommandAction::Undo);
        assert_eq!(composer.get_input(), "");

        composer.insert_text("/config");
        composer.submit();
        assert_eq!(cmd_rx.try_recv().unwrap(), CommandAction::Provider);

        // Unknown command: kept for editing, nothing sent anywhere.
        composer.insert_text("/nope");
        composer.submit();
        assert_eq!(composer.get_input(), "/nope");
        assert!(matches!(composer.status, ComposerStatus::Error(_)));
        assert!(cmd_rx.try_recv().is_err() && rx.try_recv().is_err());

        // Paths and text with arguments are ordinary prompts.
        composer.clear();
        composer.insert_text("/etc/hosts");
        composer.submit();
        assert_eq!(rx.try_recv().unwrap(), "/etc/hosts");
        composer.insert_text("/undo the last change");
        composer.submit();
        assert_eq!(rx.try_recv().unwrap(), "/undo the last change");
    }

    /// Composer rendered at (0,0,40,H) with `text`; the text area starts at (1,1).
    fn rendered(text: &str) -> (InputComposer, Buffer) {
        let mut composer = InputComposer::new(test_theme());
        composer.paste(text);
        let area = RRect::new(0, 0, 40, composer.required_height());
        let mut buf = Buffer::empty(area);
        composer.render(area, &mut buf);
        (composer, buf)
    }

    fn row_text(buf: &Buffer, y: u16) -> String {
        (0..buf.area.width)
            .map(|x| buf[(x, y)].symbol().to_string())
            .collect()
    }

    fn drag(composer: &mut InputComposer, from: (u16, u16), to: (u16, u16)) {
        use crate::ui::components::test_util::mouse;
        use crossterm::event::{MouseButton, MouseEventKind};
        composer.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            from.0,
            from.1,
        ));
        composer.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), to.0, to.1));
        composer.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), to.0, to.1));
    }

    #[test]
    fn test_single_line_text_is_visible() {
        let (_, buf) = rendered("hello");
        assert!(row_text(&buf, 1).contains("hello"));
    }

    #[test]
    fn test_unicode_editing_does_not_panic() {
        let mut composer = InputComposer::new(test_theme());
        composer.insert_text("héllo wörld");
        composer.handle_backspace();
        composer.move_cursor_left();
        composer.handle_delete();
        composer.insert_text("é");
        assert_eq!(composer.get_input(), "héllo wöré");
        assert_eq!(composer.cursor_col, 10);
    }

    #[test]
    fn test_click_places_cursor_on_clicked_char() {
        use crate::ui::components::test_util::click;
        let (mut composer, _) = rendered("one\nwide 世界 x");
        // Row 2 is the second line; "wide " is 5 cells, "世" spans cells 5-6.
        assert_eq!(
            composer.handle_mouse(click(1 + 6, 2)),
            ComposerMouse::Handled
        );
        assert_eq!((composer.cursor_line, composer.cursor_col), (1, 5));
        composer.handle_mouse(click(1 + 8, 2));
        assert_eq!((composer.cursor_line, composer.cursor_col), (1, 6));
        // Past the end of the line goes to its end.
        composer.handle_mouse(click(30, 1));
        assert_eq!((composer.cursor_line, composer.cursor_col), (0, 3));
    }

    #[test]
    fn test_drag_selects_and_typing_replaces() {
        let (mut composer, _) = rendered("hello world");
        // Drag from "w" (col 6) back to "e" (col 1).
        drag(&mut composer, (1 + 6, 1), (1 + 1, 1));
        assert_eq!(composer.selected_text().as_deref(), Some("ello "));
        composer.insert_text("X");
        assert_eq!(composer.get_input(), "hXworld");
        assert!(composer.selected_text().is_none());
    }

    #[test]
    fn test_drag_can_leave_composer_and_spans_lines() {
        let (mut composer, _) = rendered("abc\ndef");
        // Release far below and to the right of the composer: clamps to the end of the text.
        drag(&mut composer, (1 + 1, 1), (200, 50));
        assert_eq!(composer.selected_text().as_deref(), Some("bc\ndef"));
        composer.handle_backspace();
        assert_eq!(composer.get_input(), "a");
    }

    #[test]
    fn test_plain_click_does_not_leave_selection() {
        use crate::ui::components::test_util::click;
        let (mut composer, _) = rendered("hello");
        composer.handle_mouse(click(3, 1));
        composer.handle_mouse(crate::ui::components::test_util::mouse(
            crossterm::event::MouseEventKind::Up(crossterm::event::MouseButton::Left),
            3,
            1,
        ));
        assert!(composer.selected_text().is_none());
        assert!(!composer.dragging);
    }

    #[test]
    fn test_right_click_copies_selection_else_pastes() {
        use crate::ui::components::test_util::mouse;
        use crossterm::event::{MouseButton, MouseEventKind};
        let right = |c: &mut InputComposer| {
            c.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Right), 3, 1))
        };
        let (mut composer, _) = rendered("hello world");

        assert_eq!(right(&mut composer), ComposerMouse::Paste);

        drag(&mut composer, (1, 1), (1 + 5, 1));
        assert_eq!(
            right(&mut composer),
            ComposerMouse::Copy("hello".to_string())
        );
        // Copying deselects, so the next right click pastes.
        assert_eq!(right(&mut composer), ComposerMouse::Paste);
    }

    #[test]
    fn test_mouse_outside_or_disabled_composer() {
        use crate::ui::components::test_util::click;
        let (mut composer, _) = rendered("hello");
        assert_eq!(composer.handle_mouse(click(3, 20)), ComposerMouse::Ignored);

        composer.set_disabled(true);
        assert_eq!(composer.handle_mouse(click(3, 1)), ComposerMouse::Handled);
        assert!(composer.selection_anchor.is_none());
    }

    #[test]
    fn test_paste_multiline_replaces_selection_and_normalizes() {
        let mut composer = InputComposer::new(test_theme());
        composer.insert_text("start end");
        composer.selection_anchor = Some((0, 5));
        composer.cursor_col = 6; // selects the space after "start"
        composer.paste("A\r\nB\tC\u{7}\rD");
        assert_eq!(composer.get_input(), "startA\nB  C\nDend");
        assert_eq!((composer.cursor_line, composer.cursor_col), (2, 1));
    }

    #[test]
    fn test_selection_is_highlighted() {
        let (mut composer, _) = rendered("hello");
        drag(&mut composer, (1, 1), (1 + 3, 1));
        let area = RRect::new(0, 0, 40, composer.required_height());
        let mut buf = Buffer::empty(area);
        composer.render(area, &mut buf);
        let highlighted =
            |x: u16| buf[(x, 1)].bg == composer.theme.color(SemanticRole::CanvasBorder);
        assert!(highlighted(1) && highlighted(3));
        assert!(!highlighted(5));
    }
}
