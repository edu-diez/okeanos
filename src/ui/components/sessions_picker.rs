//! Session picker overlay for `/sessions`: list the project's earlier sessions and restore
//! one into the running TUI (tui-design.md §5.12b).
//!
//! The picker only holds the rows and, after `Enter`, the chosen session id. Reading the log
//! and replacing the conversation is the loop owner's job.

use super::overlay::{self, Tone};
use super::{ellipsize, rect_contains};
use crate::session::SessionInfo;
use crate::ui::theme::{SemanticRole, Theme};
use ratatui::{
    buffer::Buffer,
    layout::{Alignment, Rect as RRect},
    text::{Line, Span},
    widgets::{Paragraph, Widget},
};
use std::cell::Cell;
use std::sync::Arc;

/// Session rows shown before the list scrolls.
const MAX_ROWS: usize = 12;

/// Width of the age column, wide enough for a `2026-11-02` date, plus one cell of gap.
const AGE_WIDTH: usize = 11;

/// Sessions older than this show their date instead of a relative age.
const RELATIVE_DAYS: u64 = 30;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    id: String,
    age: String,
    prompt: String,
}

/// How long ago `then_ms` was, as `just now`, `5m ago`, `2h ago`, `3d ago` or, from
/// [`RELATIVE_DAYS`] on, the date.
pub fn age_label(now_ms: u64, then_ms: u64) -> String {
    let secs = now_ms.saturating_sub(then_ms) / 1000;
    match secs {
        0..60 => "just now".to_string(),
        60..3_600 => format!("{}m ago", secs / 60),
        3_600..86_400 => format!("{}h ago", secs / 3_600),
        _ if secs / 86_400 < RELATIVE_DAYS => format!("{}d ago", secs / 86_400),
        _ => jiff::Timestamp::from_millisecond(then_ms as i64)
            .map(|ts| ts.strftime("%Y-%m-%d").to_string())
            .unwrap_or_else(|_| "long ago".to_string()),
    }
}

#[derive(Debug)]
pub struct SessionsPicker {
    theme: Arc<Theme>,
    visible: bool,
    project: String,
    rows: Vec<Row>,
    selected: usize,
    first_visible: usize,
    /// Id of the session chosen with `Enter` or a click; `None` after Esc.
    result: Option<String>,
    panel: Cell<RRect>,
    /// Top row, first listed row and rows drawn, as of the last render.
    list: Cell<(u16, usize, usize)>,
}

impl SessionsPicker {
    pub fn new(theme: Arc<Theme>) -> Self {
        Self {
            theme,
            visible: false,
            project: String::new(),
            rows: Vec::new(),
            selected: 0,
            first_visible: 0,
            result: None,
            panel: Cell::new(RRect::default()),
            list: Cell::new((0, 0, 0)),
        }
    }

    pub fn set_theme(&mut self, theme: Arc<Theme>) {
        self.theme = theme;
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// Open the picker on `sessions` (already in display order). `now_ms` fixes the ages.
    pub fn show(&mut self, project: &str, sessions: &[SessionInfo], now_ms: u64) {
        self.project = project.to_string();
        self.rows = sessions
            .iter()
            .map(|session| Row {
                id: session.id.clone(),
                age: age_label(now_ms, session.last_event_at),
                prompt: session.preview.clone(),
            })
            .collect();
        self.selected = 0;
        self.first_visible = 0;
        self.result = None;
        self.visible = !self.rows.is_empty();
    }

    pub fn hide(&mut self) {
        self.visible = false;
    }

    /// The session id picked since the last call.
    pub fn take_selection(&mut self) -> Option<String> {
        self.result.take()
    }

    fn move_selection(&mut self, amount: isize) {
        if self.rows.is_empty() {
            return;
        }
        self.selected =
            (self.selected as isize + amount).clamp(0, self.rows.len() as isize - 1) as usize;
        let (_, first, shown) = self.list.get();
        if shown > 0 {
            if self.selected < first {
                self.first_visible = self.selected;
            } else if self.selected >= first + shown {
                self.first_visible = self.selected + 1 - shown;
            }
        }
    }

    fn accept(&mut self) {
        if let Some(row) = self.rows.get(self.selected) {
            self.result = Some(row.id.clone());
            self.hide();
        }
    }

    pub fn handle_key(&mut self, key: crossterm::event::KeyEvent) -> bool {
        use crossterm::event::{KeyCode, KeyModifiers};
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => self.hide(),
            KeyCode::Char('c') if ctrl => self.hide(),
            KeyCode::Up => self.move_selection(-1),
            KeyCode::Down => self.move_selection(1),
            KeyCode::Char('k') if ctrl => self.move_selection(-1),
            KeyCode::Char('j') if ctrl => self.move_selection(1),
            KeyCode::Home => self.move_selection(isize::MIN / 2),
            KeyCode::End => self.move_selection(isize::MAX / 2),
            KeyCode::PageUp => self.move_selection(-(MAX_ROWS as isize)),
            KeyCode::PageDown => self.move_selection(MAX_ROWS as isize),
            KeyCode::Enter => self.accept(),
            _ => return false,
        }
        true
    }

    pub fn handle_mouse(&mut self, mouse: crossterm::event::MouseEvent) {
        use crossterm::event::{MouseButton, MouseEventKind};
        if !rect_contains(self.panel.get(), mouse.column, mouse.row) {
            if matches!(mouse.kind, MouseEventKind::Down(_)) {
                self.hide();
            }
            return;
        }
        let (top, first, shown) = self.list.get();
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left)
                if mouse.row >= top && ((mouse.row - top) as usize) < shown =>
            {
                self.selected = first + (mouse.row - top) as usize;
                self.accept();
            }
            MouseEventKind::ScrollUp => self.move_selection(-1),
            MouseEventKind::ScrollDown => self.move_selection(1),
            _ => {}
        }
    }

    pub fn render(&self, area: RRect, buf: &mut Buffer) {
        if !self.visible {
            return;
        }
        let height = self.rows.len().clamp(1, MAX_ROWS) as u16 + overlay::chrome_height();
        let panel = overlay::centered(area, 70, 50, 96, height.min(area.height.saturating_sub(1)));
        self.panel.set(panel);
        let inner = overlay::modal_frame(
            buf,
            panel,
            &format!("Sessions · {}", self.project),
            Some("↑/↓ choose · Enter restore · Esc cancel"),
            Tone::Normal,
            &self.theme,
        );
        let capacity = inner.height as usize;
        let shown = capacity.min(self.rows.len().saturating_sub(self.first_visible));
        self.list.set((inner.y, self.first_visible, shown));
        // Marker column, then the age column, then the prompt.
        let prompt_width = (inner.width as usize).saturating_sub(2 + AGE_WIDTH);
        let lines: Vec<Line<'static>> = self
            .rows
            .iter()
            .enumerate()
            .skip(self.first_visible)
            .take(shown)
            .map(|(idx, row)| {
                let age = format!("{:<AGE_WIDTH$}", row.age);
                let prompt = if row.prompt.is_empty() {
                    "(no prompt)".to_string()
                } else {
                    ellipsize(&row.prompt, prompt_width)
                };
                overlay::selected_row(
                    vec![
                        Span::styled(age, self.theme.style(SemanticRole::CanvasMuted)),
                        Span::styled(prompt, self.theme.style(SemanticRole::CanvasFg)),
                    ],
                    inner.width as usize,
                    idx == self.selected,
                    &self.theme,
                )
            })
            .collect();
        Paragraph::new(lines)
            .alignment(Alignment::Left)
            .render(inner, buf);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    const NOW: u64 = 1_800_000_000_000;

    fn session(id: &str, ago_secs: u64, preview: &str) -> SessionInfo {
        SessionInfo {
            id: id.to_string(),
            cwd: String::new(),
            project_root: String::new(),
            started_at: NOW - ago_secs * 1000,
            last_event_at: NOW - ago_secs * 1000,
            event_count: 3,
            preview: preview.to_string(),
        }
    }

    fn picker(count: usize) -> SessionsPicker {
        let mut picker = SessionsPicker::new(Theme::default_dark());
        let sessions: Vec<SessionInfo> = (0..count)
            .map(|i| {
                session(
                    &format!("s{i}"),
                    120 * (i as u64 + 1),
                    &format!("prompt {i}"),
                )
            })
            .collect();
        picker.show("okeanos", &sessions, NOW);
        picker
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn age_labels_step_from_minutes_to_dates() {
        let ago = |secs: u64| age_label(NOW, NOW - secs * 1000);
        assert_eq!(ago(5), "just now");
        assert_eq!(ago(60), "1m ago");
        assert_eq!(ago(59 * 60), "59m ago");
        assert_eq!(ago(3 * 3_600), "3h ago");
        assert_eq!(ago(2 * 86_400), "2d ago");
        assert_eq!(ago(29 * 86_400), "29d ago");
        let old = ago(40 * 86_400);
        assert_eq!(old.len(), 10, "a date, not a relative age: {old}");
        assert_eq!(
            age_label(NOW, NOW + 5_000),
            "just now",
            "clock skew never panics"
        );
    }

    #[test]
    fn nothing_to_list_does_not_open() {
        let mut picker = SessionsPicker::new(Theme::default_dark());
        picker.show("okeanos", &[], NOW);
        assert!(!picker.is_visible());
    }

    #[test]
    fn enter_picks_the_selected_session_and_esc_picks_none() {
        let mut picker = picker(3);
        assert!(picker.is_visible());
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Down));
        assert_eq!(picker.selected, 2, "clamped to the last row");
        picker.handle_key(key(KeyCode::Enter));
        assert!(!picker.is_visible());
        assert_eq!(picker.take_selection().as_deref(), Some("s2"));
        assert_eq!(picker.take_selection(), None, "taken once");

        picker.show("okeanos", &[session("a", 10, "x")], NOW);
        picker.handle_key(key(KeyCode::Esc));
        assert!(!picker.is_visible());
        assert_eq!(picker.take_selection(), None);
    }

    #[test]
    fn home_and_end_jump_to_the_ends() {
        let mut picker = picker(5);
        picker.handle_key(key(KeyCode::End));
        assert_eq!(picker.selected, 4);
        picker.handle_key(key(KeyCode::Home));
        assert_eq!(picker.selected, 0);
    }

    fn draw(picker: &SessionsPicker, width: u16, height: u16) -> String {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| picker.render(frame.area(), frame.buffer_mut()))
            .unwrap();
        crate::ui::components::test_util::buffer_text(terminal.backend().buffer())
    }

    #[test]
    fn rows_show_age_and_prompt_and_long_prompts_are_cut() {
        let mut picker = SessionsPicker::new(Theme::default_dark());
        picker.show(
            "okeanos",
            &[
                session("a", 120, "Fix the parser"),
                session("b", 7_300, &"long ".repeat(60)),
                session("c", 9_000, ""),
            ],
            NOW,
        );
        for (width, height) in [(80, 24), (120, 40)] {
            let text = draw(&picker, width, height);
            assert!(text.contains("Sessions · okeanos"), "{text}");
            assert!(text.contains("2m ago"), "{text}");
            assert!(text.contains("Fix the parser"), "{text}");
            assert!(text.contains("2h ago"), "{text}");
            assert!(text.contains('…'), "the long prompt is cut: {text}");
            assert!(text.contains("(no prompt)"), "{text}");
            assert!(text.contains("Enter restore"), "{text}");
        }
    }

    #[test]
    fn a_long_list_scrolls_with_the_selection() {
        let mut picker = picker(30);
        let _ = draw(&picker, 100, 40);
        for _ in 0..20 {
            picker.handle_key(key(KeyCode::Down));
            let _ = draw(&picker, 100, 40);
        }
        let text = draw(&picker, 100, 40);
        assert!(text.contains("prompt 20"), "{text}");
        assert!(!text.contains("prompt 0 "), "the top scrolled out: {text}");
    }
}
