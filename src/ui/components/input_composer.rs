//! Input composer component — multi-line text area per tui-design.md §5.9.
//!
//! Multi-line editing, Enter to submit, Shift+Enter for newline,
//! Ctrl+C to cancel in-flight turn, Ctrl+Q to exit.
//! Slash commands inline: a lone `/word` (`/undo`, `/redo`, `/help`, `/provider`, …) runs the
//! command instead of being sent to the model.

use crate::events::{Answer, AnswerStatus, Question, QuestionOption};
use crate::model::ImagePart;
use crate::ui::components::command_palette::CommandAction;
use crate::ui::project::ProjectInfo;
use crate::ui::theme::{SemanticRole, Theme};
use ratatui::{
    buffer::Buffer,
    layout::Rect as RRect,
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
/// On Windows bracketed paste is unavailable, so pasted text arrives as
/// keystrokes; the window must be wide enough for a terminal emulator to
/// deliver a whole multi-line paste.
const PASTE_BURST: std::time::Duration = std::time::Duration::from_millis(100);

/// A position in the text: (line, char column).
type Pos = (usize, usize);

/// Byte offset of char column `col` in `line` (end of line if past it).
fn byte_at(line: &str, col: usize) -> usize {
    line.char_indices().nth(col).map_or(line.len(), |(i, _)| i)
}

/// Char-column spans of `[Image N]` markers on a line: `(start, end, id)`.
fn image_marker_spans(line: &str) -> Vec<(usize, usize, usize)> {
    let mut spans = Vec::new();
    let mut search_from = 0;
    while let Some(rel) = line[search_from..].find("[Image ") {
        let byte_start = search_from + rel;
        let after_prefix = byte_start + "[Image ".len();
        let rest = &line[after_prefix..];
        let digit_len = rest.chars().take_while(|c| c.is_ascii_digit()).count();
        if digit_len == 0 {
            search_from = after_prefix;
            continue;
        }
        let id: usize = rest[..digit_len].parse().unwrap_or(0);
        let byte_end = after_prefix + digit_len;
        if line.as_bytes().get(byte_end) != Some(&b']') {
            search_from = after_prefix;
            continue;
        }
        let byte_end = byte_end + 1;
        let start = line[..byte_start].chars().count();
        let end = line[..byte_end].chars().count();
        spans.push((start, end, id));
        search_from = byte_end;
    }
    spans
}

/// Marker that contains char column `col` (half-open `[start, end)`).
fn marker_at(line: &str, col: usize) -> Option<(usize, usize, usize)> {
    image_marker_spans(line)
        .into_iter()
        .find(|(start, end, _)| col >= *start && col < *end)
}

/// Braille frames of the "working" indicator, advanced every [`SPINNER_MS`].
use super::SPINNER;
const SPINNER_MS: u128 = 100;

/// Most text rows the composer shows before it scrolls.
const MAX_ROWS: usize = 10;
/// Width of the ` › ` prompt column at the start of the composer's text rows.
const PROMPT_W: u16 = 3;

/// Most prompts that can wait for the running turn to end.
pub const MAX_QUEUED: usize = 5;

/// Most steering messages that can wait for the running turn to pick them up.
pub const MAX_STEERING: usize = crate::harness::steering::MAX_PENDING;

/// Split `line` into visual rows of at most `width` cells, as contiguous char ranges
/// `(start, end)`. Rows break after a space where possible, else inside a long word.
/// An empty line is one empty row.
fn wrap_ranges(line: &str, width: usize) -> Vec<(usize, usize)> {
    let width = width.max(1);
    let chars: Vec<char> = line.chars().collect();
    let widths: Vec<usize> = chars.iter().map(|c| c.width().unwrap_or(0)).collect();
    let mut rows = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        let (mut end, mut used, mut last_break) = (start, 0, None);
        while end < chars.len() && used + widths[end] <= width {
            used += widths[end];
            end += 1;
            if chars[end - 1] == ' ' {
                last_break = Some(end);
            }
        }
        if end == start {
            end = start + 1; // a char wider than the whole row
        } else if end < chars.len()
            && let Some(b) = last_break
        {
            end = b;
        }
        rows.push((start, end));
        start = end;
    }
    if rows.is_empty() {
        rows.push((0, 0));
    }
    rows
}

/// One visual row of the text: chars `start..end` of logical line `line`.
#[derive(Debug, Clone, Copy)]
struct VisualRow {
    line: usize,
    start: usize,
    end: usize,
    /// Last row of its line: the cursor may sit at `end`, after the last char.
    last: bool,
}

/// Elapsed time as `42s` or `3m 07s`.
fn format_elapsed(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m {:02}s", secs / 60, secs % 60)
    }
}

/// A prompt submitted from the composer, keeping any attached images bound to its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposerSubmission {
    pub text: String,
    pub images: Vec<ImagePart>,
}

impl ComposerSubmission {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            images: Vec::new(),
        }
    }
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
    /// A turn is running. The composer stays editable; Enter queues the prompt instead of
    /// sending it.
    busy: bool,
    /// When the in-flight turn started, for the "working" indicator.
    busy_since: Option<std::time::Instant>,
    /// Prompts waiting for the turn to end, as last reported by the app (plus the ones
    /// queued since, so the cap holds within a frame).
    queued: usize,
    /// Steering messages sent to the running turn that it has not picked up yet.
    steering: usize,
    /// Cells per row that text wraps at (the text width minus one for the cursor).
    wrap_width: usize,
    /// First visual row shown, so the cursor stays visible past [`MAX_ROWS`].
    scroll: usize,
    status: ComposerStatus,
    on_submit: Option<mpsc::Sender<ComposerSubmission>>,
    /// Receives prompts submitted while a turn runs (falls back to `on_submit` when unset).
    on_queue: Option<mpsc::Sender<ComposerSubmission>>,
    /// Receives messages for the running turn (`Enter` while busy, M45). Without it `Enter`
    /// queues, as before.
    on_steer: Option<mpsc::Sender<String>>,
    on_command: Option<mpsc::Sender<CommandAction>>,
    /// Receives answers for questions shown in the composer.
    on_answer: Option<mpsc::Sender<Answer>>,
    /// Submitted prompts and commands, oldest first (this session).
    history: Vec<String>,
    /// Entry being shown while browsing with Up/Down; `None` when editing a fresh prompt.
    history_pos: Option<usize>,
    /// What was typed before browsing started, restored when Down passes the newest entry.
    history_draft: String,
    placeholder: String,
    show_key_hints: bool,
    /// Images pasted into the composer as `(marker_id, image)`, matching `[Image <id>]` in text.
    pending_images: Vec<(usize, ImagePart)>,
    /// Next image marker number to assign.
    next_image_marker: usize,
    /// Folder and branch shown in the top border; nothing when the name is empty.
    project: ProjectInfo,
    /// Current mode - normal input or showing a question.
    mode: ComposerMode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComposerMode {
    /// Normal input mode for user prompts.
    Normal,
    /// Showing a question from the model (ask tool).
    Question {
        id: String,
        question: String,
        options: Vec<QuestionOption>,
        allow_free_text: bool,
        selected: usize,
        typing: bool,
        input: String,
        cursor: usize,
    },
}

/// Current composer status.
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
            busy: false,
            busy_since: None,
            queued: 0,
            steering: 0,
            wrap_width: 77,
            scroll: 0,
            status: ComposerStatus::Ready,
            on_submit: None,
            on_queue: None,
            on_steer: None,
            on_command: None,
            on_answer: None,
            history: Vec::new(),
            history_pos: None,
            history_draft: String::new(),
            placeholder: "Describe what you want to do…".to_string(),
            show_key_hints: true,
            pending_images: Vec::new(),
            next_image_marker: 1,
            project: ProjectInfo::default(),
            mode: ComposerMode::Normal,
        }
    }

    /// The folder and branch to show in the top border.
    pub fn set_project(&mut self, project: ProjectInfo) {
        self.project = project;
    }

    /// ` name · ⎇ branch ` within `room` cells: the branch is cut first, then dropped, then
    /// the name is cut. `None` when not even a short name fits.
    fn project_title(&self, room: usize) -> Option<Line<'static>> {
        use unicode_width::UnicodeWidthStr;
        const BRANCH_SEP: &str = " · ⎇ ";
        let name = self.project.name.as_str();
        if name.is_empty() || room < 4 {
            return None;
        }
        let fg = self.theme.style(SemanticRole::CanvasFg);
        let muted = self.theme.style(SemanticRole::CanvasMuted);
        // One blank cell either side of the title.
        let text_room = room - 2;
        let mut spans = vec![Span::raw(" ")];
        let with_branch = self.project.branch.as_deref().and_then(|branch| {
            let branch_room = text_room.checked_sub(name.width() + BRANCH_SEP.width())?;
            (branch_room >= branch.width().min(4)).then(|| super::ellipsize(branch, branch_room))
        });
        match with_branch {
            Some(branch) => {
                spans.push(Span::styled(name.to_string(), fg));
                spans.push(Span::styled(BRANCH_SEP, muted));
                spans.push(Span::styled(branch, muted));
            }
            None => spans.push(Span::styled(super::ellipsize(name, text_room), fg)),
        }
        spans.push(Span::raw(" "));
        Some(Line::from(spans))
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
    pub fn on_submit(&mut self, tx: mpsc::Sender<ComposerSubmission>) {
        self.on_submit = Some(tx);
    }

    /// Take the submit channel (for swapping between tabs).
    pub fn take_on_submit(&mut self) -> Option<mpsc::Sender<ComposerSubmission>> {
        self.on_submit.take()
    }

    /// Restore the submit channel (for swapping between tabs).
    pub fn restore_on_submit(&mut self, tx: Option<mpsc::Sender<ComposerSubmission>>) {
        self.on_submit = tx;
    }

    /// Set the channel that receives prompts submitted while a turn runs.
    pub fn on_queue(&mut self, tx: mpsc::Sender<ComposerSubmission>) {
        self.on_queue = Some(tx);
    }

    /// Take the queue channel (for swapping between tabs).
    pub fn take_on_queue(&mut self) -> Option<mpsc::Sender<ComposerSubmission>> {
        self.on_queue.take()
    }

    /// Restore the queue channel (for swapping between tabs).
    pub fn restore_on_queue(&mut self, tx: Option<mpsc::Sender<ComposerSubmission>>) {
        self.on_queue = tx;
    }

    /// Set the channel that receives messages for the running turn (steering). With it,
    /// `Enter` during a turn steers and `Alt+Enter` queues; without it `Enter` queues.
    pub fn on_steer(&mut self, tx: mpsc::Sender<String>) {
        self.on_steer = Some(tx);
    }

    /// Take the steer channel (for swapping between tabs).
    pub fn take_on_steer(&mut self) -> Option<mpsc::Sender<String>> {
        self.on_steer.take()
    }

    /// Restore the steer channel (for swapping between tabs).
    pub fn restore_on_steer(&mut self, tx: Option<mpsc::Sender<String>>) {
        self.on_steer = tx;
    }

    /// Set how many prompts are queued, for the hint row and the queue cap.
    pub fn set_queued(&mut self, queued: usize) {
        self.queued = queued;
    }

    /// Set how many steering messages the turn has not picked up yet, for the hint row and
    /// the cap.
    pub fn set_steering(&mut self, steering: usize) {
        self.steering = steering;
    }

    /// Set the channel that receives `/commands` typed into the composer.
    pub fn on_command(&mut self, tx: mpsc::Sender<CommandAction>) {
        self.on_command = Some(tx);
    }

    /// Take the command channel (for swapping between tabs).
    pub fn take_on_command(&mut self) -> Option<mpsc::Sender<CommandAction>> {
        self.on_command.take()
    }

    /// Restore the command channel (for swapping between tabs).
    pub fn restore_on_command(&mut self, tx: Option<mpsc::Sender<CommandAction>>) {
        self.on_command = tx;
    }

    /// Set the channel that receives answers for questions shown in the composer.
    pub fn on_answer(&mut self, tx: mpsc::Sender<Answer>) {
        self.on_answer = Some(tx);
    }

    /// Take the answer channel (for swapping between tabs).
    pub fn take_on_answer(&mut self) -> Option<mpsc::Sender<Answer>> {
        self.on_answer.take()
    }

    /// Restore the answer channel (for swapping between tabs).
    pub fn restore_on_answer(&mut self, tx: Option<mpsc::Sender<Answer>>) {
        self.on_answer = tx;
    }

    /// Swap the composer state (draft text, question mode, etc.) with another composer,
    /// preserving the channel references.
    pub fn swap_state(&mut self, other: &mut Self) {
        // Save channels (but NOT on_answer - that's tied to the TerminalApp's answer_tx)
        let self_on_submit = self.on_submit.take();
        let self_on_queue = self.on_queue.take();
        let self_on_steer = self.on_steer.take();
        let self_on_command = self.on_command.take();

        let other_on_submit = other.on_submit.take();
        let other_on_queue = other.on_queue.take();
        let other_on_steer = other.on_steer.take();
        let other_on_command = other.on_command.take();

        // Swap all state
        std::mem::swap(self, other);

        // Restore channels (but NOT on_answer - that's tied to the TerminalApp's answer_tx)
        self.on_submit = self_on_submit;
        self.on_queue = self_on_queue;
        self.on_steer = self_on_steer;
        self.on_command = self_on_command;

        other.on_submit = other_on_submit;
        other.on_queue = other_on_queue;
        other.on_steer = other_on_steer;
        other.on_command = other_on_command;
    }

    /// Replace the input with `text` (the user takes a queued prompt back to edit it).
    pub fn set_input(&mut self, text: &str) {
        self.history_pos = None;
        self.set_text(text);
    }

    /// Replace the input with `text` and restore any attached `images` (e.g. recalled queued
    /// prompt or unavailable-model fallback).
    pub fn set_input_with_images(&mut self, text: &str, images: Vec<ImagePart>) {
        self.history_pos = None;
        self.set_text(text);
        if images.is_empty() {
            return;
        }
        // Extract existing `[Image N]` markers in order, or assign sequential IDs if none exist.
        let mut marker_ids = Vec::new();
        let mut rest = text;
        while let Some(pos) = rest.find("[Image ") {
            let after = &rest[pos + 7..];
            if let Some(end) = after.find(']') {
                if let Ok(id) = after[..end].parse::<usize>()
                    && id > 0
                    && !marker_ids.contains(&id)
                {
                    marker_ids.push(id);
                }
                rest = &after[end + 1..];
            } else {
                break;
            }
        }
        let mut next_id = marker_ids.iter().copied().max().unwrap_or(0) + 1;
        for (idx, image) in images.into_iter().enumerate() {
            let id = if let Some(&existing) = marker_ids.get(idx) {
                existing
            } else {
                let assigned = next_id;
                next_id += 1;
                self.insert_text(&format!("[Image {assigned}]"));
                assigned
            };
            self.pending_images.push((id, image));
        }
        self.next_image_marker = self
            .pending_images
            .iter()
            .map(|(id, _)| *id)
            .max()
            .unwrap_or(0)
            + 1;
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

    /// Set the full width of the composer; text wraps inside its borders, after the prompt
    /// glyph and before the right padding, leaving a cell for the cursor at the end of a row.
    pub fn set_max_width(&mut self, width: u16) {
        let text = width.saturating_sub(2 + PROMPT_W + 1);
        self.wrap_width = (text as usize).saturating_sub(1).max(1);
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

    /// Mark a turn as running or finished. The composer stays editable either way.
    pub fn set_busy(&mut self, busy: bool) {
        if busy {
            self.busy_since.get_or_insert_with(std::time::Instant::now);
            self.status = ComposerStatus::Running;
        } else {
            self.busy_since = None;
            self.status = ComposerStatus::Ready;
        }
        self.busy = busy;
    }

    /// Whether a turn is running.
    pub fn is_busy(&self) -> bool {
        self.busy
    }

    /// Show a message in the hint row until the next key.
    pub fn set_error(&mut self, error: String) {
        self.status = ComposerStatus::Error(error);
    }

    /// Show a question from the model (ask tool) in the composer.
    pub fn show_question(&mut self, question: Question) {
        let options = question.options;
        let allow_free_text = question.allow_free_text;
        let typing = options.is_empty() && allow_free_text;
        self.mode = ComposerMode::Question {
            id: question.id,
            question: question.question,
            options,
            allow_free_text,
            selected: 0,
            typing,
            input: String::new(),
            cursor: 0,
        };
        // Clear any existing input
        self.lines = vec![String::new()];
        self.cursor_line = 0;
        self.cursor_col = 0;
        self.selection_anchor = None;
        self.dragging = false;
    }

    /// Hide the current question and return to normal mode.
    pub fn hide_question(&mut self) {
        if matches!(self.mode, ComposerMode::Question { .. }) {
            self.mode = ComposerMode::Normal;
            self.lines = vec![String::new()];
            self.cursor_line = 0;
            self.cursor_col = 0;
            self.selection_anchor = None;
            self.dragging = false;
        }
    }

    /// Check if a question is currently being shown.
    pub fn is_showing_question(&self) -> bool {
        matches!(self.mode, ComposerMode::Question { .. })
    }

    /// Get the current question ID if showing a question.
    pub fn current_question_id(&self) -> Option<&str> {
        match &self.mode {
            ComposerMode::Question { id, .. } => Some(id),
            ComposerMode::Normal => None,
        }
    }

    /// Get the current question if showing one.
    pub fn current_question(&self) -> Option<(String, Vec<QuestionOption>, bool)> {
        match &self.mode {
            ComposerMode::Question {
                id,
                question,
                options,
                allow_free_text,
                ..
            } => Some((id.clone(), options.clone(), *allow_free_text)),
            ComposerMode::Normal => None,
        }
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
        self.pending_images.clear();
        self.next_image_marker = 1;
    }

    /// Up on the first row: show the previous prompt. Returns false when there is
    /// nothing to recall or the cursor isn't on the first row (the caller moves it).
    fn history_older(&mut self) -> bool {
        let rows = self.visual_rows();
        if self.cursor_row(&rows) != 0 || self.history.is_empty() {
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

    /// Down on the last row while browsing: the next prompt, then the draft again.
    fn history_newer(&mut self) -> bool {
        let Some(pos) = self.history_pos else {
            return false;
        };
        let rows = self.visual_rows();
        if self.cursor_row(&rows) + 1 < rows.len() {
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
        self.pending_images.clear();
        self.next_image_marker = 1;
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
        if !self.visible {
            return false;
        }
        if matches!(
            self.status,
            ComposerStatus::Error(_) | ComposerStatus::Cancelled
        ) {
            self.status = if self.busy {
                ComposerStatus::Running
            } else {
                ComposerStatus::Ready
            };
        }
        let in_paste_burst = self
            .last_key_at
            .is_some_and(|t| now.duration_since(t) < PASTE_BURST);
        self.last_key_at = Some(now);

        use crossterm::event::{KeyCode, KeyModifiers};

        // Handle question mode first
        if matches!(&self.mode, ComposerMode::Question { .. }) {
            return self.handle_question_key_internal(key);
        }

        match key.code {
            KeyCode::Enter => {
                if key.modifiers.contains(KeyModifiers::SHIFT) || in_paste_burst {
                    // Shift+Enter (or a pasted line break): newline
                    self.insert_newline();
                } else if key.modifiers.contains(KeyModifiers::ALT) {
                    // Alt+Enter: during a turn, queue for after it instead of steering
                    self.submit_as(false);
                } else {
                    // Enter: submit (during a turn: steer it)
                    self.submit();
                }
                true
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
                let rows = self.visual_rows();
                self.cursor_col = rows[self.cursor_row(&rows)].start;
                true
            }
            KeyCode::End => {
                self.selection_anchor = None;
                let rows = self.visual_rows();
                let row = rows[self.cursor_row(&rows)];
                self.cursor_col = self.col_at(&row, usize::MAX);
                true
            }
            KeyCode::Tab => {
                // Insert 2 spaces for tab
                self.insert_text("  ");
                true
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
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

    /// Handle keyboard input when showing a question (internal method that avoids borrow issues).
    fn handle_question_key_internal(&mut self, key: crossterm::event::KeyEvent) -> bool {
        use crossterm::event::{KeyCode, KeyModifiers};

        // Extract question data
        let (mut selected, mut typing, mut input, mut cursor, options, allow_free_text) = if let ComposerMode::Question {
            selected,
            typing,
            input,
            cursor,
            options,
            allow_free_text,
            ..
        } = &mut self.mode
        {
            (*selected, *typing, input.clone(), *cursor, options.clone(), *allow_free_text)
        } else {
            return false;
        };

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            // Ctrl+C cancels the question
            self.hide_question();
            return true;
        }

        if typing {
            let result = self.handle_question_text_key(key, &mut input, &mut cursor, &options, allow_free_text);
            // Update the mode with the new values
            if let ComposerMode::Question { input: mode_input, cursor: mode_cursor, .. } = &mut self.mode {
                *mode_input = input;
                *mode_cursor = cursor;
            }
            return result;
        }

        match key.code {
            KeyCode::Esc => {
                // Esc cancels the question
                self.hide_question();
                true
            }
            KeyCode::Enter => {
                // Enter confirms the selection
                self.submit_question_answer(selected, &mut input, &options, allow_free_text);
                true
            }
            KeyCode::Up | KeyCode::BackTab => {
                if selected > 0 {
                    selected -= 1;
                }
                if let ComposerMode::Question { selected: mode_selected, .. } = &mut self.mode {
                    *mode_selected = selected;
                }
                true
            }
            KeyCode::Down | KeyCode::Tab => {
                let max = self.question_row_count(&options, allow_free_text).saturating_sub(1);
                if selected < max {
                    selected += 1;
                }
                if let ComposerMode::Question { selected: mode_selected, .. } = &mut self.mode {
                    *mode_selected = selected;
                }
                true
            }
            KeyCode::Home => {
                selected = 0;
                if let ComposerMode::Question { selected: mode_selected, .. } = &mut self.mode {
                    *mode_selected = selected;
                }
                true
            }
            KeyCode::End => {
                selected = self.question_row_count(&options, allow_free_text).saturating_sub(1);
                if let ComposerMode::Question { selected: mode_selected, .. } = &mut self.mode {
                    *mode_selected = selected;
                }
                true
            }
            KeyCode::Char(c @ '1'..='9') if !ctrl => {
                let n = c as usize - '1' as usize;
                if n < self.question_row_count(&options, allow_free_text) {
                    selected = n;
                    if let ComposerMode::Question { selected: mode_selected, .. } = &mut self.mode {
                        *mode_selected = selected;
                    }
                }
                true
            }
            _ => false,
        }
    }

    /// Handle keyboard input when showing a question.
    fn handle_question_key(
        &mut self,
        key: crossterm::event::KeyEvent,
        selected: &mut usize,
        typing: &mut bool,
        input: &mut String,
        cursor: &mut usize,
        options: &[QuestionOption],
        allow_free_text: bool,
    ) -> bool {
        use crossterm::event::{KeyCode, KeyModifiers};

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            // Ctrl+C cancels the question
            self.hide_question();
            return true;
        }

        if *typing {
            return self.handle_question_text_key(key, input, cursor, options, allow_free_text);
        }

        match key.code {
            KeyCode::Esc => {
                // Esc cancels the question
                self.hide_question();
                true
            }
            KeyCode::Enter => {
                // Enter confirms the selection
                self.submit_question_answer(*selected, input, options, allow_free_text);
                true
            }
            KeyCode::Up | KeyCode::BackTab => {
                if *selected > 0 {
                    *selected -= 1;
                }
                true
            }
            KeyCode::Down | KeyCode::Tab => {
                let max = self.question_row_count(options, allow_free_text).saturating_sub(1);
                if *selected < max {
                    *selected += 1;
                }
                true
            }
            KeyCode::Home => {
                *selected = 0;
                true
            }
            KeyCode::End => {
                *selected = self.question_row_count(options, allow_free_text).saturating_sub(1);
                true
            }
            KeyCode::Char(c @ '1'..='9') if !ctrl => {
                let n = c as usize - '1' as usize;
                if n < self.question_row_count(options, allow_free_text) {
                    *selected = n;
                }
                true
            }
            _ => false,
        }
    }

    /// Handle text input for a question's "Other..." field.
    fn handle_question_text_key(
        &mut self,
        key: crossterm::event::KeyEvent,
        input: &mut String,
        cursor: &mut usize,
        options: &[QuestionOption],
        allow_free_text: bool,
    ) -> bool {
        use crossterm::event::{KeyCode, KeyModifiers};

        match key.code {
            KeyCode::Enter => {
                // Submit the typed answer
                self.submit_question_answer(options.len(), input, options, allow_free_text);
                true
            }
            KeyCode::Esc => {
                // Back to options if available, otherwise cancel
                if !options.is_empty() {
                    *input = String::new();
                    *cursor = 0;
                    // Switch back to option selection mode
                    // We need to update the mode - this is a bit tricky since we're in a closure
                    // We'll handle this by returning true and letting the caller update
                    // Actually, we can't easily change mode from here. Let's just return true
                    // and handle the mode switch in the caller.
                } else {
                    self.hide_question();
                }
                true
            }
            KeyCode::Left => {
                *cursor = cursor.saturating_sub(1);
                true
            }
            KeyCode::Right => {
                *cursor = (*cursor + 1).min(input.chars().count());
                true
            }
            KeyCode::Home => {
                *cursor = 0;
                true
            }
            KeyCode::End => {
                *cursor = input.chars().count();
                true
            }
            KeyCode::Backspace if *cursor > 0 => {
                let (start, end) = (self.byte_at(*cursor - 1), self.byte_at(*cursor));
                input.replace_range(start..end, "");
                *cursor -= 1;
                true
            }
            KeyCode::Delete if *cursor < input.chars().count() => {
                let (start, end) = (self.byte_at(*cursor), self.byte_at(*cursor + 1));
                input.replace_range(start..end, "");
                true
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                input.insert(*cursor, c);
                *cursor += 1;
                true
            }
            _ => false,
        }
    }

    /// Submit the question answer.
    fn submit_question_answer(
        &mut self,
        selected: usize,
        input: &mut String,
        options: &[QuestionOption],
        allow_free_text: bool,
    ) {
        let (id, answer, option) = if selected < options.len() {
            // Selected an option
            let opt = &options[selected];
            (self.current_question_id().unwrap().to_string(), Some(opt.label.clone()), Some(selected))
        } else if allow_free_text && !input.trim().is_empty() {
            // Typed free text
            (self.current_question_id().unwrap().to_string(), Some(input.trim().to_string()), None)
        } else {
            // Cancelled or invalid
            (self.current_question_id().unwrap().to_string(), None, None)
        };

        // Send the answer through the answer channel
        if let Some(on_answer) = &self.on_answer {
            let answer_event = Answer {
                id,
                status: if answer.is_some() {
                    AnswerStatus::Answered
                } else {
                    AnswerStatus::Cancelled
                },
                answer,
                option,
            };
            let _ = on_answer.try_send(answer_event);
        }

        // Hide the question
        self.hide_question();
    }

    /// Count selectable rows for a question (options + "Other..." if applicable).
    fn question_row_count(&self, options: &[QuestionOption], allow_free_text: bool) -> usize {
        let count = options.len();
        if allow_free_text && !options.is_empty() {
            count + 1 // "Other..." row
        } else {
            count
        }
    }

    fn byte_at(&self, col: usize) -> usize {
        if let Some(line) = self.lines.get(self.cursor_line) {
            line.char_indices().nth(col).map_or(line.len(), |(i, _)| i)
        } else {
            0
        }
    }

    fn line_len(&self, idx: usize) -> usize {
        self.lines.get(idx).map_or(0, |l| l.chars().count())
    }

    /// The text as it is laid out at the current width, top to bottom.
    fn visual_rows(&self) -> Vec<VisualRow> {
        self.lines
            .iter()
            .enumerate()
            .flat_map(|(line, text)| {
                let ranges = wrap_ranges(text, self.wrap_width);
                let count = ranges.len();
                ranges
                    .into_iter()
                    .enumerate()
                    .map(move |(i, (start, end))| VisualRow {
                        line,
                        start,
                        end,
                        last: i + 1 == count,
                    })
            })
            .collect()
    }

    /// Index in `rows` of the row holding the cursor. A cursor at the break between two
    /// rows of one line belongs to the second.
    fn cursor_row(&self, rows: &[VisualRow]) -> usize {
        rows.iter()
            .position(|r| r.line == self.cursor_line && (self.cursor_col < r.end || r.last))
            .unwrap_or(rows.len().saturating_sub(1))
    }

    /// Cells between the start of `row` and char column `col` of its line.
    fn cell_offset(&self, row: &VisualRow, col: usize) -> usize {
        self.lines[row.line]
            .chars()
            .skip(row.start)
            .take(col.saturating_sub(row.start))
            .map(|c| c.width().unwrap_or(0))
            .sum()
    }

    /// Char column in `row` under cell offset `x`; past the row's end, its last position.
    fn col_at(&self, row: &VisualRow, x: usize) -> usize {
        let mut used = 0;
        for (i, ch) in self.lines[row.line]
            .chars()
            .enumerate()
            .skip(row.start)
            .take(row.end - row.start)
        {
            used += ch.width().unwrap_or(0);
            if x < used {
                return i;
            }
        }
        if row.last {
            row.end
        } else {
            row.end.saturating_sub(1).max(row.start)
        }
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

    /// Paste an image into the composer. The image will be submitted with the next prompt.
    /// An inline marker `[Image N]` is inserted at the cursor position so the user can
    /// see, move, or delete it like regular text.
    pub fn paste_image(&mut self, image: ImagePart) {
        let id = self.next_image_marker;
        self.next_image_marker += 1;
        self.pending_images.push((id, image));
        self.insert_text(&format!("[Image {id}]"));
    }

    /// Prune any pending images whose `[Image N]` marker was deleted or edited out of the text.
    fn sync_pending_images(&mut self) {
        if self.pending_images.is_empty() {
            return;
        }
        let text = self.get_input();
        self.pending_images
            .retain(|(id, _)| text.contains(&format!("[Image {id}]")));
        if self.pending_images.is_empty() {
            self.next_image_marker = 1;
        }
    }

    /// Take any pending images whose markers remain in the composer, clearing the buffer.
    pub fn take_pending_images(&mut self) -> Vec<ImagePart> {
        self.sync_pending_images();
        self.next_image_marker = 1;
        std::mem::take(&mut self.pending_images)
            .into_iter()
            .map(|(_, image)| image)
            .collect()
    }

    /// Remove a specific image by its marker number (1-based), also removing its `[Image N]`
    /// marker from the composer text if present. Returns the removed image if found.
    pub fn remove_image(&mut self, marker: usize) -> Option<ImagePart> {
        let pos = self
            .pending_images
            .iter()
            .position(|(id, _)| *id == marker)?;
        let (_, image) = self.pending_images.remove(pos);
        let token = format!("[Image {marker}]");
        for line in &mut self.lines {
            if let Some(byte_pos) = line.find(&token) {
                line.replace_range(byte_pos..byte_pos + token.len(), "");
                break;
            }
        }
        self.cursor_col = self.cursor_col.min(self.line_len(self.cursor_line));
        if self.pending_images.is_empty() {
            self.next_image_marker = 1;
        }
        Some(image)
    }

    /// Check if there are any pending images.
    pub fn has_pending_images(&self) -> bool {
        !self.pending_images.is_empty()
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
        self.sync_pending_images();
        true
    }

    /// Remove the `[Image N]` marker spanning `start..end` on the current line and drop its image.
    fn delete_marker_span(&mut self, start: usize, end: usize, id: usize) {
        let line = &mut self.lines[self.cursor_line];
        let from = byte_at(line, start);
        let to = byte_at(line, end);
        line.drain(from..to);
        self.cursor_col = start;
        self.pending_images.retain(|(marker, _)| *marker != id);
        if self.pending_images.is_empty() {
            self.next_image_marker = 1;
        }
        self.sync_pending_images();
    }

    fn handle_backspace(&mut self) {
        if self.delete_selection() {
            return;
        }
        if self.cursor_col > 0 {
            let line = &self.lines[self.cursor_line];
            // Backspace deletes the char before the cursor; if that char is inside an
            // `[Image N]` marker, remove the whole marker in one step.
            if let Some((start, end, id)) = marker_at(line, self.cursor_col - 1) {
                self.delete_marker_span(start, end, id);
                return;
            }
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
        self.sync_pending_images();
    }

    fn handle_delete(&mut self) {
        if self.delete_selection() || self.cursor_line >= self.lines.len() {
            return;
        }
        if self.cursor_col < self.line_len(self.cursor_line) {
            let line = &self.lines[self.cursor_line];
            // Delete removes the char at the cursor; take the whole `[Image N]` if hit.
            if let Some((start, end, id)) = marker_at(line, self.cursor_col) {
                self.delete_marker_span(start, end, id);
                return;
            }
            let line = &mut self.lines[self.cursor_line];
            let start = byte_at(line, self.cursor_col);
            let end = byte_at(line, self.cursor_col + 1);
            line.drain(start..end);
        } else if self.cursor_line + 1 < self.lines.len() {
            // Merge with next line
            let next_line = self.lines.remove(self.cursor_line + 1);
            self.lines[self.cursor_line].push_str(&next_line);
        }
        self.sync_pending_images();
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
        let rows = self.visual_rows();
        let at = self.cursor_row(&rows);
        if at > 0 {
            let x = self.cell_offset(&rows[at], self.cursor_col);
            let target = rows[at - 1];
            self.cursor_line = target.line;
            self.cursor_col = self.col_at(&target, x);
        }
    }

    fn move_cursor_down(&mut self) {
        self.selection_anchor = None;
        let rows = self.visual_rows();
        let at = self.cursor_row(&rows);
        if at + 1 < rows.len() {
            let x = self.cell_offset(&rows[at], self.cursor_col);
            let target = rows[at + 1];
            self.cursor_line = target.line;
            self.cursor_col = self.col_at(&target, x);
        }
    }

    /// Map a screen cell to a text position. Rows below the text clamp to the last row
    /// and columns past a row's end to its end, so a drag can leave the composer.
    fn position_at(&self, column: u16, row: u16) -> Pos {
        let area = self.text_area;
        let row = row.clamp(area.y, area.y + area.height.saturating_sub(1));
        let rows = self.visual_rows();
        let target = rows[(self.scroll + (row - area.y) as usize).min(rows.len() - 1)];
        let x = column.saturating_sub(area.x) as usize;
        (target.line, self.col_at(&target, x))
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
        self.submit_as(true);
    }

    /// Send the input. During a turn, `steer` sends it to the running turn (when a steering
    /// channel is set); otherwise it waits in the queue for the turn to end.
    fn submit_as(&mut self, steer: bool) {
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
        if input.is_empty() {
            self.sync_pending_images();
            return;
        }
        self.sync_pending_images();
        if self.busy
            && steer
            && let Some(tx) = &self.on_steer
        {
            if self.has_pending_images() {
                self.set_error(
                    "Images cannot be sent while steering; press Alt+Enter to queue".to_string(),
                );
                return;
            }
            // Full: keep the text here instead of dropping it.
            if self.steering >= MAX_STEERING {
                self.set_error(format!(
                    "{MAX_STEERING} steering messages are waiting: let the agent pick them up first"
                ));
                return;
            }
            let _ = tx.try_send(input);
            self.steering += 1;
        } else if self.busy {
            // The turn runs on: keep the prompt for when it ends. A full queue keeps the
            // text here instead of dropping it.
            if self.queued >= MAX_QUEUED {
                self.set_error(format!(
                    "Queue is full ({MAX_QUEUED} prompts): wait for the turn to end"
                ));
                return;
            }
            let images = self.take_pending_images();
            if let Some(tx) = self.on_queue.as_ref().or(self.on_submit.as_ref()) {
                let _ = tx.try_send(ComposerSubmission {
                    text: input,
                    images,
                });
            }
            self.queued += 1;
        } else if self.on_submit.is_some() {
            let images = self.take_pending_images();
            if let Some(tx) = &self.on_submit {
                let _ = tx.try_send(ComposerSubmission {
                    text: input,
                    images,
                });
            }
        }
        self.clear();
    }

    /// Get the height needed for the composer: 1-10 text rows (wrapped) and its borders,
    /// the bottom one carrying the key hints.
    pub fn required_height(&self) -> u16 {
        self.visual_rows().len().clamp(1, MAX_ROWS) as u16 + 2
    }

    /// Build the styled spans of one visual row (chars `row.start..row.end` of its line).
    /// The cursor is drawn over the character it is on (or a blank cell at the end of the
    /// line) so it never shifts the text, which keeps screen columns and text columns
    /// aligned for the mouse.
    fn line_spans(&self, row: &VisualRow, line: &str) -> Vec<Span<'static>> {
        let idx = row.line;
        let base = self.theme.style(SemanticRole::CanvasFg);
        let selected = base.bg(self.theme.color(SemanticRole::Selection));
        let cursor_modifier = if self.reduced_motion {
            Modifier::REVERSED
        } else {
            Modifier::REVERSED | Modifier::SLOW_BLINK
        };
        let selection = self.selection_range();
        let show_cursor = idx == self.cursor_line;
        let cursor_col = self.cursor_col;

        let mut spans = Vec::new();
        let mut run = String::new();
        let mut run_style = base;
        // One cell per char, plus on a line's last row a trailing one standing for the
        // newline / end of line.
        let chars = line
            .chars()
            .skip(row.start)
            .take(row.end - row.start)
            .map(Some)
            .chain(row.last.then_some(None));
        for (col, ch) in (row.start..).zip(chars) {
            let is_cursor = show_cursor && col == cursor_col;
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

    /// The "working" hint: an animated braille spinner and the time the turn has run.
    fn working_hint(&self) -> String {
        let secs = self.busy_since.map_or(0, |t| t.elapsed().as_secs());
        let spinner = if self.reduced_motion {
            "…"
        } else {
            let frame = self
                .busy_since
                .map_or(0, |t| t.elapsed().as_millis() / SPINNER_MS);
            SPINNER[frame as usize % SPINNER.len()]
        };
        let steering = match self.steering {
            0 => String::new(),
            n => format!(" · {n} steering"),
        };
        let queued = match self.queued {
            0 => String::new(),
            n => format!(" · {n} queued"),
        };
        let status = format!(
            " {spinner} Working… {}{steering}{queued}",
            format_elapsed(secs)
        );
        // With a draft in the box, name the keys when the row is wide enough for them.
        if self.on_steer.is_some() && !self.get_input().trim().is_empty() {
            let keys = format!("{status} · Enter steers · Alt+Enter queues · Esc to cancel ");
            if keys.chars().count() <= self.wrap_width + 1 {
                return keys;
            }
        }
        format!("{status} · Esc to cancel ")
    }

    /// Render a question in the composer.
    fn render_question(
        &mut self,
        area: RRect,
        buf: &mut Buffer,
        question: &str,
        options: &[QuestionOption],
        allow_free_text: bool,
        selected: usize,
        typing: bool,
        input: &str,
        cursor: usize,
    ) {
        let muted = self.theme.style(SemanticRole::CanvasMuted);
        let accent = self.theme.style(SemanticRole::Accent);
        let fg = self.theme.style(SemanticRole::CanvasFg);
        let selected_style = self.theme.style(SemanticRole::Selection);

        let mut block = Block::default()
            .borders(Borders::ALL)
            .border_set(self.theme.border_set())
            .border_style(self.theme.style(SemanticRole::Warn))
            .style(
                self.theme
                    .style_bg(SemanticRole::CanvasFg, SemanticRole::Surface),
            )
            .title(Line::from(Span::styled(" Question ", accent)).left_aligned());

        let inner = block.inner(area);
        block.render(area, buf);

        let inner_width = inner.width as usize;
        let mut lines: Vec<Line> = Vec::new();

        // Question text (wrapped)
        for line in super::wrap_text(question, inner_width) {
            lines.push(Line::from(Span::styled(line, fg)));
        }
        lines.push(Line::default()); // blank line

        if typing {
            // Text input mode
            lines.push(Line::from(Span::styled("Your answer (Other…):", muted)));
            let room = inner_width.saturating_sub(2).max(1);
            let chars: Vec<char> = input.chars().collect();
            let start = (cursor + 1).saturating_sub(room);
            let shown: Vec<char> = chars.iter().skip(start).take(room).copied().collect();
            let at = cursor - start;
            let before: String = shown.iter().take(at).collect();
            let under = shown.get(at).map_or(" ".to_string(), char::to_string);
            let after: String = shown.iter().skip(at + 1).collect();
            let cursor_style = fg.add_modifier(Modifier::REVERSED);
            lines.push(Line::from(vec![
                Span::styled("› ", accent),
                Span::styled(before, fg),
                Span::styled(under, cursor_style),
                Span::styled(after, fg),
            ]));
            lines.push(Line::default());
            lines.push(Line::from(Span::styled("Enter send · Esc back · Ctrl+C cancel", muted)));
        } else {
            // Option selection mode
            let row_count = self.question_row_count(options, allow_free_text);
            for i in 0..row_count {
                let is_selected = i == selected;
                if i < options.len() {
                    let opt = &options[i];
                    let marker = if is_selected { "▸ " } else { "  " };
                    let label = format!("{}{}. {}", marker, i + 1, opt.label);
                    let style = if is_selected { selected_style } else { fg };
                    lines.push(Line::from(Span::styled(label, style)));
                    if let Some(desc) = &opt.description {
                        if is_selected || options.len() <= 3 {
                            // Show description for selected or if few options
                            for line in super::wrap_text(desc, inner_width.saturating_sub(4)) {
                                lines.push(Line::from(Span::styled(format!("    {}", line), muted)));
                            }
                        }
                    }
                } else if allow_free_text && !options.is_empty() {
                    // "Other..." row
                    let marker = if is_selected { "▸ " } else { "  " };
                    let label = format!("{}{}. Other…", marker, i + 1);
                    let style = if is_selected { selected_style } else { fg };
                    lines.push(Line::from(Span::styled(label, style)));
                }
            }
            lines.push(Line::default());
            let keys = format!("↑/↓ or 1-{} choose · Enter confirm · Esc cancel · Ctrl+C cancel", row_count.max(1));
            lines.push(Line::from(Span::styled(keys, muted)));
        }

        // Render the lines
        let height = inner.height as usize;
        let display_lines: Vec<Line> = lines.into_iter().take(height).collect();
        Paragraph::new(display_lines).render(inner, buf);
    }

    /// The hint row: a message to the user, the working indicator while a turn runs, or
    /// the key bindings.
    fn hint_text(&self) -> String {
        if let ComposerStatus::Error(message) = &self.status {
            return format!(" {message} ");
        }
        if self.busy {
            return self.working_hint();
        }
        let images_hint = if self.has_pending_images() {
            format!(" · {} image(s) attached", self.pending_images.len())
        } else {
            String::new()
        };
        match self.queued {
            0 => format!(
                " Enter: send · Shift+Enter: newline · Ctrl+P: commands · Ctrl+Q: exit{images_hint} "
            ),
            n => {
                format!(
                    " {n} queued · Enter: send next · ↑: edit · Esc: clear · Ctrl+P: commands{images_hint} "
                )
            }
        }
    }

    /// Render the input composer.
    pub fn render(&mut self, area: RRect, buf: &mut Buffer) {
        if !self.visible {
            self.area = RRect::default();
            self.text_area = RRect::default();
            return;
        }

        // Handle question mode rendering
        if matches!(&self.mode, ComposerMode::Question { .. }) {
            // Extract the values we need to avoid double borrow
            let (question, options, allow_free_text, selected, typing, input, cursor) = if let ComposerMode::Question {
                question,
                options,
                allow_free_text,
                selected,
                typing,
                input,
                cursor,
                ..
            } = &self.mode
            {
                (question.clone(), options.clone(), *allow_free_text, *selected, *typing, input.clone(), *cursor)
            } else {
                unreachable!()
            };
            self.render_question(area, buf, &question, &options, allow_free_text, selected, typing, &input, cursor);
            return;
        }

        let muted = self.theme.style(SemanticRole::CanvasMuted);
        let mut block = Block::default()
            .borders(Borders::ALL)
            .border_set(self.theme.border_set())
            .border_style(if self.busy {
                self.theme.style(SemanticRole::Warn)
            } else {
                self.theme.style(SemanticRole::CanvasBorder)
            })
            .style(
                self.theme
                    .style_bg(SemanticRole::CanvasFg, SemanticRole::Surface),
            );
        let mut images_width = 0;
        if self.has_pending_images() {
            let count = self.pending_images.len();
            let plural = if count == 1 { "" } else { "s" };
            let label = Line::from(Span::styled(format!(" {count} image{plural} "), muted));
            images_width = label.width() + 1;
            block = block.title(label.right_aligned());
        }
        // Keep the corners and one rule cell before the image count.
        let room = (area.width as usize).saturating_sub(2 + images_width);
        if let Some(title) = self.project_title(room) {
            block = block.title(title.left_aligned());
        }
        let hints = if self.show_key_hints {
            self.hint_text()
        } else {
            String::new()
        };
        if !hints.is_empty() {
            let style = if matches!(self.status, ComposerStatus::Error(_)) {
                self.theme.style(SemanticRole::Error)
            } else {
                muted
            };
            block = block.title_bottom(Line::from(Span::styled(hints, style)).right_aligned());
        }

        let inner = block.inner(area);
        block.render(area, buf);

        // The prompt glyph's column, then the text, then one cell of padding.
        let prompt = RRect::new(inner.x, inner.y, PROMPT_W.min(inner.width), inner.height);
        let text_area = RRect::new(
            prompt.right(),
            inner.y,
            inner.width.saturating_sub(PROMPT_W + 1),
            inner.height,
        );
        self.area = area;
        self.text_area = text_area;
        self.wrap_width = (text_area.width as usize).saturating_sub(1).max(1);

        // Scroll just enough to keep the cursor row on screen.
        let rows = self.visual_rows();
        let height = (text_area.height as usize).max(1);
        let cursor_at = self.cursor_row(&rows);
        self.scroll = self
            .scroll
            .min(rows.len().saturating_sub(height))
            .min(cursor_at);
        if cursor_at >= self.scroll + height {
            self.scroll = cursor_at + 1 - height;
        }

        // Build the input text with cursor and selection
        let mut display_lines: Vec<Line> = rows
            .iter()
            .skip(self.scroll)
            .take(height)
            .map(|row| Line::from(self.line_spans(row, &self.lines[row.line])))
            .collect();

        // Show placeholder after the cursor if empty
        if self.lines.len() == 1
            && self.lines[0].is_empty()
            && let Some(first) = display_lines.first_mut()
        {
            first.spans.push(Span::styled(
                self.placeholder.clone(),
                self.theme.style(SemanticRole::CanvasMuted),
            ));
        }

        if inner.height > 0 {
            if self.scroll == 0 {
                Line::from(Span::styled(" › ", self.theme.style(SemanticRole::Accent)))
                    .render(prompt, buf);
            }
            Paragraph::new(display_lines).render(text_area, buf);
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
        assert!(!composer.is_busy());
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
    fn test_busy_state() {
        let mut composer = InputComposer::new(test_theme());
        composer.set_busy(true);
        assert!(composer.is_busy());
        assert_eq!(composer.status, ComposerStatus::Running);
        composer.set_busy(false);
        assert!(!composer.is_busy());
        assert_eq!(composer.status, ComposerStatus::Ready);
    }

    #[test]
    fn the_composer_stays_editable_and_queues_while_a_turn_runs() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let mut composer = InputComposer::new(test_theme());
        let (tx, mut rx) = mpsc::channel(8);
        let (queue_tx, mut queue_rx) = mpsc::channel(8);
        composer.on_submit(tx);
        composer.on_queue(queue_tx);
        composer.set_busy(true);

        assert!(composer.handle_key(key(KeyCode::Char('h'))));
        assert!(composer.handle_key(key(KeyCode::Char('i'))));
        assert_eq!(composer.get_input(), "hi");
        composer.submit();
        assert_eq!(queue_rx.try_recv().unwrap().text, "hi");
        assert!(rx.try_recv().is_err(), "nothing is sent during the turn");
        assert_eq!(composer.get_input(), "");
        assert_eq!(composer.queued, 1);

        // Idle again: Enter sends as before.
        composer.set_busy(false);
        composer.set_queued(0);
        composer.insert_text("now");
        composer.submit();
        assert_eq!(rx.try_recv().unwrap().text, "now");
    }

    #[test]
    fn enter_steers_the_running_turn_and_alt_enter_queues_for_after_it() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut composer = InputComposer::new(test_theme());
        let (tx, mut rx) = mpsc::channel(8);
        let (queue_tx, mut queue_rx) = mpsc::channel(8);
        let (steer_tx, mut steer_rx) = mpsc::channel(8);
        composer.on_submit(tx);
        composer.on_queue(queue_tx);
        composer.on_steer(steer_tx);
        composer.set_busy(true);

        composer.insert_text("use sqlite instead");
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        composer.handle_key_at(
            enter,
            std::time::Instant::now() + std::time::Duration::from_secs(1),
        );
        assert_eq!(steer_rx.try_recv().unwrap(), "use sqlite instead");
        assert!(queue_rx.try_recv().is_err() && rx.try_recv().is_err());
        assert_eq!((composer.steering, composer.queued), (1, 0));
        assert_eq!(composer.get_input(), "");

        composer.insert_text("then add a test");
        let alt_enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT);
        composer.handle_key_at(
            alt_enter,
            std::time::Instant::now() + std::time::Duration::from_secs(2),
        );
        assert_eq!(queue_rx.try_recv().unwrap().text, "then add a test");
        assert!(steer_rx.try_recv().is_err());
        assert_eq!((composer.steering, composer.queued), (1, 1));

        // Idle: Enter sends as before, steering is not involved.
        composer.set_busy(false);
        composer.insert_text("next");
        composer.submit();
        assert_eq!(rx.try_recv().unwrap().text, "next");
        assert!(steer_rx.try_recv().is_err());
    }

    #[test]
    fn a_full_steering_inbox_keeps_the_text_in_the_composer() {
        let mut composer = InputComposer::new(test_theme());
        let (steer_tx, mut steer_rx) = mpsc::channel(16);
        composer.on_steer(steer_tx);
        composer.set_busy(true);
        composer.set_steering(MAX_STEERING);
        composer.insert_text("one more");
        composer.submit();
        assert_eq!(composer.get_input(), "one more");
        assert!(steer_rx.try_recv().is_err());
        assert!(matches!(composer.status, ComposerStatus::Error(ref m) if m.contains("steering")));
    }

    #[test]
    fn the_hint_row_names_the_steering_keys_when_there_is_a_draft_and_room() {
        let mut composer = InputComposer::new(test_theme());
        let (steer_tx, _steer_rx) = mpsc::channel(4);
        composer.on_steer(steer_tx);
        composer.set_busy(true);
        composer.set_max_width(100);
        assert!(
            !composer.hint_text().contains("Enter steers"),
            "no draft yet"
        );
        composer.insert_text("change course");
        let hint = composer.hint_text();
        assert!(
            hint.contains("Enter steers · Alt+Enter queues · Esc to cancel"),
            "{hint}"
        );

        composer.set_steering(1);
        composer.set_queued(2);
        composer.set_max_width(100);
        assert!(
            composer
                .hint_text()
                .contains("Working… 0s · 1 steering · 2 queued")
        );

        // Too narrow for the keys: the working indicator and Esc stay.
        composer.set_max_width(60);
        let hint = composer.hint_text();
        assert!(
            !hint.contains("Alt+Enter") && hint.contains("Esc to cancel"),
            "{hint}"
        );
    }

    #[test]
    fn a_busy_composer_shows_its_text_and_cursor_at_both_sizes() {
        for width in [80u16, 120] {
            let mut composer = InputComposer::new(test_theme());
            composer.set_max_width(width);
            composer.set_busy(true);
            composer.set_queued(1);
            composer.paste("draft the next prompt");
            let area = RRect::new(0, 0, width, composer.required_height());
            let mut buf = Buffer::empty(area);
            composer.render(area, &mut buf);
            assert!(row_text(&buf, 1).contains("draft the next prompt"));
            let hint = row_text(&buf, area.height - 1);
            assert!(
                hint.contains("Working…") && hint.contains("1 queued"),
                "{hint}"
            );
            let cursor = (0..width).any(|x| buf[(x, 1)].modifier.contains(Modifier::REVERSED));
            assert!(cursor, "the cursor is drawn while a turn runs");
        }
    }

    #[test]
    fn a_full_queue_keeps_the_text_in_the_composer() {
        let mut composer = InputComposer::new(test_theme());
        let (queue_tx, mut queue_rx) = mpsc::channel(16);
        composer.on_queue(queue_tx);
        composer.set_busy(true);
        composer.set_queued(MAX_QUEUED);
        composer.insert_text("one more");
        composer.submit();
        assert_eq!(composer.get_input(), "one more");
        assert!(queue_rx.try_recv().is_err());
        assert!(matches!(composer.status, ComposerStatus::Error(ref m) if m.contains("full")));
    }

    #[test]
    fn the_hint_row_keeps_the_working_indicator_next_to_the_queue_count() {
        let mut composer = InputComposer::new(test_theme());
        composer.set_busy(true);
        composer.set_queued(2);
        let hint = composer.hint_text();
        assert!(
            hint.contains("Working… 0s · 2 queued · Esc to cancel"),
            "{hint}"
        );
        composer.set_busy(false);
        assert!(composer.hint_text().contains("2 queued"));
        composer.set_queued(0);
        assert!(composer.hint_text().contains("Enter: send"));
    }

    #[test]
    fn a_composer_slash_command_is_not_queued_during_a_turn() {
        let mut composer = InputComposer::new(test_theme());
        let (queue_tx, mut queue_rx) = mpsc::channel(4);
        let (cmd_tx, mut cmd_rx) = mpsc::channel(4);
        composer.on_queue(queue_tx);
        composer.on_command(cmd_tx);
        composer.set_busy(true);
        composer.insert_text("/undo");
        composer.submit();
        assert_eq!(cmd_rx.try_recv().unwrap(), CommandAction::Undo);
        assert!(queue_rx.try_recv().is_err());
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
        assert_eq!(rx.try_recv().unwrap().text, "a\nb");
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
        assert_eq!(received.text, "test prompt");
        assert!(received.images.is_empty());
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
        assert_eq!(rx.try_recv().unwrap().text, "/etc/hosts");
        composer.insert_text("/undo the last change");
        composer.submit();
        assert_eq!(rx.try_recv().unwrap().text, "/undo the last change");
    }

    /// First text column: the left border, then the ` › ` prompt column.
    const X: u16 = 1 + PROMPT_W;

    /// Composer rendered at (0,0,40,H) with `text`; the text area starts at (X,1).
    fn rendered(text: &str) -> (InputComposer, Buffer) {
        let mut composer = InputComposer::new(test_theme());
        composer.set_max_width(40);
        composer.paste(text);
        let area = RRect::new(0, 0, 40, composer.required_height());
        let mut buf = Buffer::empty(area);
        composer.render(area, &mut buf);
        (composer, buf)
    }

    #[test]
    fn top_border_names_the_project_and_cuts_the_branch_first() {
        let top_row = |composer: &mut InputComposer, width: u16| {
            let area = RRect::new(0, 0, width, composer.required_height());
            let mut buf = Buffer::empty(area);
            composer.render(area, &mut buf);
            crate::ui::components::test_util::buffer_text(&buf)
                .lines()
                .next()
                .unwrap()
                .to_string()
        };
        let mut composer = InputComposer::new(test_theme());
        assert_eq!(top_row(&mut composer, 30), format!("╭{}╮", "─".repeat(28)));

        composer.set_project(ProjectInfo {
            name: "okeanos".into(),
            branch: Some("chore/dependency-cleanup".into()),
        });
        let row = top_row(&mut composer, 50);
        assert!(
            row.starts_with("╭ okeanos · ⎇ chore/dependency-cleanup ─"),
            "{row}"
        );
        assert!(row.ends_with("─╮"), "{row}");
        let row = top_row(&mut composer, 28);
        assert_eq!(row, "╭ okeanos · ⎇ chore/depen… ╮");
        let row = top_row(&mut composer, 16);
        assert!(row.starts_with("╭ okeanos ─"), "{row}");
        let row = top_row(&mut composer, 8);
        assert_eq!(row, "╭ oke… ╮");

        composer.paste_image(crate::model::ImagePart {
            media_type: "image/png".into(),
            data: String::new(),
        });
        let row = top_row(&mut composer, 44);
        assert_eq!(row, "╭ okeanos · ⎇ chore/dependency-… ─ 1 image ╮");
    }

    #[test]
    fn wrap_ranges_break_after_spaces_and_split_long_words() {
        let text = |line: &str, w| {
            wrap_ranges(line, w)
                .into_iter()
                .map(|(s, e)| line.chars().skip(s).take(e - s).collect::<String>())
                .collect::<Vec<_>>()
        };
        assert_eq!(text("aaa bbb ccc", 7), ["aaa ", "bbb ccc"]);
        assert_eq!(text("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        assert_eq!(text("ab 世界世界", 5), ["ab ", "世界", "世界"]);
        assert_eq!(wrap_ranges("", 5), [(0, 0)]);
        assert_eq!(text("short", 40), ["short"]);
    }

    #[test]
    fn long_text_wraps_instead_of_running_off_the_box() {
        let mut composer = InputComposer::new(test_theme());
        composer.set_max_width(26); // 20 text cells, 19 before the cursor cell
        composer.paste("one two three four five six seven eight nine ten");
        let height = composer.required_height();
        assert!(height > 3, "grows with the wrapped rows: {height}");
        let area = RRect::new(0, 0, 26, height);
        let mut buf = Buffer::empty(area);
        composer.render(area, &mut buf);
        let screen: Vec<String> = (1..height - 1).map(|y| row_text(&buf, y)).collect();
        assert!(screen.iter().all(|r| r.chars().count() == 26));
        assert!(screen[0].starts_with("│ › "), "{screen:#?}");
        let joined: String = screen
            .iter()
            .map(|r| {
                r.trim_matches(|c| c == '│' || c == '›' || c == ' ')
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join(" ");
        assert!(joined.contains("nine ten"), "{screen:#?}");
        assert!(screen[0].contains("one two three four"), "{screen:#?}");
        assert!(
            !screen[0].contains("five"),
            "wrapped at the edge: {screen:#?}"
        );
    }

    #[test]
    fn up_and_down_move_between_wrapped_rows_and_history_waits_for_the_first_row() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let mut composer = InputComposer::new(test_theme());
        composer.set_max_width(10); // wraps at 7 cells: four rows
        let (tx, _rx) = mpsc::channel(8);
        composer.on_submit(tx);
        composer.insert_text("old");
        composer.submit();
        composer.insert_text("aaaa bbbb cccc dddd");
        let rows = composer.visual_rows();
        assert!(rows.len() >= 3, "{rows:?}");

        let row_of = |c: &InputComposer| c.cursor_row(&c.visual_rows());
        assert_eq!(row_of(&composer), rows.len() - 1);
        composer.handle_key(key(KeyCode::Up));
        assert_eq!(composer.get_input(), "aaaa bbbb cccc dddd");
        assert_eq!(row_of(&composer), rows.len() - 2);
        composer.handle_key(key(KeyCode::Down));
        assert_eq!(row_of(&composer), rows.len() - 1);

        for _ in 0..rows.len() - 1 {
            composer.handle_key(key(KeyCode::Up));
        }
        assert_eq!(row_of(&composer), 0);
        composer.handle_key(key(KeyCode::Up)); // first row: now it recalls
        assert_eq!(composer.get_input(), "old");
    }

    #[test]
    fn clicking_a_wrapped_row_places_the_cursor_in_that_row() {
        use crate::ui::components::test_util::click;
        let mut composer = InputComposer::new(test_theme());
        composer.set_max_width(17);
        composer.paste("aaaa bbbb cccc dddd"); // wraps at 10 cells: "aaaa bbbb " / "cccc dddd"
        let area = RRect::new(0, 0, 17, composer.required_height());
        composer.render(area, &mut Buffer::empty(area));
        composer.handle_mouse(click(X + 2, 2)); // third char of the second row
        assert_eq!((composer.cursor_line, composer.cursor_col), (0, 12));
    }

    #[test]
    fn a_cursor_past_ten_rows_scrolls_the_text() {
        let mut composer = InputComposer::new(test_theme());
        composer.set_max_width(12);
        composer.paste(&(0..30).map(|i| format!("w{i} ")).collect::<String>());
        let height = composer.required_height();
        assert_eq!(height, MAX_ROWS as u16 + 2);
        let area = RRect::new(0, 0, 12, height);
        let mut buf = Buffer::empty(area);
        composer.render(area, &mut buf);
        let text: String = (1..height - 1).map(|y| row_text(&buf, y)).collect();
        assert!(text.contains("w29"), "the cursor's rows are shown: {text}");
        assert!(!text.contains("w0 "), "the start scrolled off: {text}");
    }

    #[test]
    fn a_running_turn_shows_an_animated_working_hint() {
        let mut composer = InputComposer::new(test_theme());
        composer.set_max_width(80);
        composer.set_busy(true);
        let render = |c: &mut InputComposer| {
            let area = RRect::new(0, 0, 80, c.required_height());
            let mut buf = Buffer::empty(area);
            c.render(area, &mut buf);
            row_text(&buf, area.height - 1)
        };
        let hint = render(&mut composer);
        assert!(hint.contains("Working… 0s · Esc to cancel"), "{hint}");
        assert!(SPINNER.iter().any(|f| hint.contains(f)), "{hint}");

        composer.busy_since = Some(std::time::Instant::now() - std::time::Duration::from_secs(125));
        assert!(render(&mut composer).contains("Working… 2m 05s"));

        composer.reduced_motion = true;
        let hint = render(&mut composer);
        assert!(hint.contains("… Working…") && !SPINNER.iter().any(|f| hint.contains(f)));

        composer.set_busy(false);
        assert!(render(&mut composer).contains("Enter: send"));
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
            composer.handle_mouse(click(X + 6, 2)),
            ComposerMouse::Handled
        );
        assert_eq!((composer.cursor_line, composer.cursor_col), (1, 5));
        composer.handle_mouse(click(X + 8, 2));
        assert_eq!((composer.cursor_line, composer.cursor_col), (1, 6));
        // Past the end of the line goes to its end.
        composer.handle_mouse(click(30, 1));
        assert_eq!((composer.cursor_line, composer.cursor_col), (0, 3));
    }

    #[test]
    fn test_drag_selects_and_typing_replaces() {
        let (mut composer, _) = rendered("hello world");
        // Drag from "w" (col 6) back to "e" (col 1).
        drag(&mut composer, (X + 6, 1), (X + 1, 1));
        assert_eq!(composer.selected_text().as_deref(), Some("ello "));
        composer.insert_text("X");
        assert_eq!(composer.get_input(), "hXworld");
        assert!(composer.selected_text().is_none());
    }

    #[test]
    fn test_drag_can_leave_composer_and_spans_lines() {
        let (mut composer, _) = rendered("abc\ndef");
        // Release far below and to the right of the composer: clamps to the end of the text.
        drag(&mut composer, (X + 1, 1), (200, 50));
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

        drag(&mut composer, (X, 1), (X + 5, 1));
        assert_eq!(
            right(&mut composer),
            ComposerMouse::Copy("hello".to_string())
        );
        // Copying deselects, so the next right click pastes.
        assert_eq!(right(&mut composer), ComposerMouse::Paste);
    }

    #[test]
    fn test_mouse_outside_composer_and_while_busy() {
        use crate::ui::components::test_util::click;
        let (mut composer, _) = rendered("hello");
        assert_eq!(composer.handle_mouse(click(3, 20)), ComposerMouse::Ignored);

        composer.set_busy(true);
        assert_eq!(
            composer.handle_mouse(click(X + 2, 1)),
            ComposerMouse::Handled
        );
        assert_eq!(composer.cursor_col, 2, "editable while a turn runs");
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
        drag(&mut composer, (X, 1), (X + 3, 1));
        let area = RRect::new(0, 0, 40, composer.required_height());
        let mut buf = Buffer::empty(area);
        composer.render(area, &mut buf);
        let highlighted = |x: u16| buf[(x, 1)].bg == composer.theme.color(SemanticRole::Selection);
        assert!(highlighted(X) && highlighted(X + 2));
        assert!(!highlighted(X + 4));
    }

    #[test]
    fn test_paste_image_shows_in_hint() {
        let mut composer = InputComposer::new(test_theme());
        let image = crate::model::ImagePart {
            media_type: "image/png".to_string(),
            data: "base64data".to_string(),
        };
        composer.paste_image(image);
        assert!(composer.has_pending_images());
        assert_eq!(composer.pending_images.len(), 1);
        let hint = composer.hint_text();
        assert!(hint.contains("1 image(s) attached"));
    }

    #[test]
    fn test_paste_multiple_images_shows_in_hint() {
        let mut composer = InputComposer::new(test_theme());
        let image1 = crate::model::ImagePart {
            media_type: "image/png".to_string(),
            data: "base64data1".to_string(),
        };
        let image2 = crate::model::ImagePart {
            media_type: "image/jpeg".to_string(),
            data: "base64data2".to_string(),
        };
        composer.paste_image(image1);
        composer.paste_image(image2);
        assert!(composer.has_pending_images());
        assert_eq!(composer.pending_images.len(), 2);
        let hint = composer.hint_text();
        assert!(hint.contains("2 image(s) attached"));
    }

    #[test]
    fn test_take_pending_images_clears_buffer() {
        let mut composer = InputComposer::new(test_theme());
        let image = crate::model::ImagePart {
            media_type: "image/png".to_string(),
            data: "base64data".to_string(),
        };
        composer.paste_image(image);
        assert!(composer.has_pending_images());
        let images = composer.take_pending_images();
        assert_eq!(images.len(), 1);
        assert!(!composer.has_pending_images());
    }

    #[test]
    fn test_paste_image_inserts_marker() {
        let mut composer = InputComposer::new(test_theme());
        let image = crate::model::ImagePart {
            media_type: "image/png".to_string(),
            data: "base64data".to_string(),
        };
        composer.paste_image(image);
        // Marker should be inserted at cursor
        assert_eq!(composer.get_input(), "[Image 1]");
        assert_eq!(composer.cursor_col, 9); // length of "[Image 1]"
    }

    #[test]
    fn test_paste_multiple_images_inserts_numbered_markers() {
        let mut composer = InputComposer::new(test_theme());
        let image1 = crate::model::ImagePart {
            media_type: "image/png".to_string(),
            data: "base64data1".to_string(),
        };
        let image2 = crate::model::ImagePart {
            media_type: "image/jpeg".to_string(),
            data: "base64data2".to_string(),
        };
        composer.paste_image(image1);
        composer.paste_image(image2);
        assert_eq!(composer.get_input(), "[Image 1][Image 2]");
        assert_eq!(composer.pending_images.len(), 2);
    }

    #[test]
    fn test_remove_image_by_marker() {
        let mut composer = InputComposer::new(test_theme());
        let image1 = crate::model::ImagePart {
            media_type: "image/png".to_string(),
            data: "base64data1".to_string(),
        };
        let image2 = crate::model::ImagePart {
            media_type: "image/jpeg".to_string(),
            data: "base64data2".to_string(),
        };
        composer.paste_image(image1);
        composer.paste_image(image2);
        // Remove first image
        let removed = composer.remove_image(1);
        assert!(removed.is_some());
        assert_eq!(composer.pending_images.len(), 1);
        assert_eq!(composer.get_input(), "[Image 2]");
        // The remaining image should still be removable by its original marker (2)
        assert_eq!(composer.pending_images[0].1.data, "base64data2");
        let removed2 = composer.remove_image(2);
        assert_eq!(removed2.unwrap().data, "base64data2");
        assert!(!composer.has_pending_images());
        assert_eq!(composer.get_input(), "");
    }

    #[test]
    fn test_backspace_deletes_whole_image_marker() {
        let mut composer = InputComposer::new(test_theme());
        let image = crate::model::ImagePart {
            media_type: "image/png".to_string(),
            data: "base64data".to_string(),
        };
        composer.insert_text("hi ");
        composer.paste_image(image);
        assert_eq!(composer.get_input(), "hi [Image 1]");
        assert!(composer.has_pending_images());
        // One Backspace at the end removes the whole marker, not just `]`.
        composer.handle_backspace();
        assert_eq!(composer.get_input(), "hi ");
        assert!(!composer.has_pending_images());
        assert_eq!(composer.cursor_col, 3);
    }

    #[test]
    fn test_delete_removes_whole_image_marker() {
        let mut composer = InputComposer::new(test_theme());
        let image = crate::model::ImagePart {
            media_type: "image/png".to_string(),
            data: "base64data".to_string(),
        };
        composer.paste_image(image);
        composer.insert_text(" x");
        assert_eq!(composer.get_input(), "[Image 1] x");
        // Place cursor on the `[` and Delete once.
        composer.cursor_col = 0;
        composer.handle_delete();
        assert_eq!(composer.get_input(), " x");
        assert!(!composer.has_pending_images());
    }

    #[test]
    fn test_backspace_inside_marker_removes_whole_marker() {
        let mut composer = InputComposer::new(test_theme());
        composer.paste_image(crate::model::ImagePart {
            media_type: "image/png".to_string(),
            data: "base64data".to_string(),
        });
        // Cursor in the middle of `[Image 1]` (after "Image").
        composer.cursor_col = 6;
        composer.handle_backspace();
        assert_eq!(composer.get_input(), "");
        assert!(!composer.has_pending_images());
    }

    #[test]
    fn test_image_marker_spans_finds_markers() {
        assert_eq!(image_marker_spans(""), &[]);
        assert_eq!(image_marker_spans("nope"), &[]);
        assert_eq!(image_marker_spans("[Image 1]"), &[(0, 9, 1)]);
        assert_eq!(
            image_marker_spans("a [Image 2] b [Image 10]"),
            &[(2, 11, 2), (14, 24, 10)]
        );
    }

    #[test]
    fn test_clear_resets_image_state() {
        let mut composer = InputComposer::new(test_theme());
        let image = crate::model::ImagePart {
            media_type: "image/png".to_string(),
            data: "base64data".to_string(),
        };
        composer.paste_image(image);
        composer.clear();
        assert!(!composer.has_pending_images());
        assert_eq!(composer.next_image_marker, 1);
    }
}
