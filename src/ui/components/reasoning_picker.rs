//! Session-local reasoning-level picker used by `/thinking`.

use super::overlay::{self, Tone};
use super::rect_contains;
use crate::ui::theme::{SemanticRole, Theme};
use ratatui::{
    buffer::Buffer,
    layout::{Alignment, Rect as RRect},
    text::Span,
    widgets::{Paragraph, Widget},
};
use std::cell::Cell;
use std::sync::Arc;

#[derive(Debug)]
pub struct ReasoningPicker {
    theme: Arc<Theme>,
    visible: bool,
    model: String,
    levels: Vec<Option<String>>,
    current: Option<String>,
    selected: usize,
    first_visible: usize,
    result: Option<String>,
    panel: Cell<RRect>,
    rows: Cell<(u16, usize, usize)>,
}

impl ReasoningPicker {
    pub fn new(theme: Arc<Theme>) -> Self {
        Self {
            theme,
            visible: false,
            model: String::new(),
            levels: Vec::new(),
            current: None,
            selected: 0,
            first_visible: 0,
            result: None,
            panel: Cell::new(RRect::default()),
            rows: Cell::new((0, 0, 0)),
        }
    }

    pub fn set_theme(&mut self, theme: Arc<Theme>) {
        self.theme = theme;
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub fn show(&mut self, model: &str, levels: &[String], current: Option<&str>) {
        self.model = model.to_string();
        self.levels = std::iter::once(None)
            .chain(levels.iter().cloned().map(Some))
            .collect();
        self.current = current.map(str::to_string);
        self.selected = self
            .levels
            .iter()
            .position(|level| level.as_deref().unwrap_or("default") == current.unwrap_or("default"))
            .unwrap_or(0);
        self.first_visible = 0;
        self.result = None;
        self.visible = true;
    }

    pub fn hide(&mut self) {
        self.visible = false;
    }

    pub fn take_selection(&mut self) -> Option<String> {
        self.result.take()
    }

    fn move_selection(&mut self, amount: isize) {
        if self.levels.is_empty() {
            return;
        }
        self.selected =
            (self.selected as isize + amount).clamp(0, self.levels.len() as isize - 1) as usize;
        let (_, visible_start, visible_count) = self.rows.get();
        if visible_count > 0 {
            if self.selected < visible_start {
                self.first_visible = self.selected;
            } else if self.selected >= visible_start + visible_count {
                self.first_visible = self.selected + 1 - visible_count;
            }
        }
    }

    fn accept(&mut self) {
        if let Some(level) = self.levels.get(self.selected) {
            self.result = Some(level.clone().unwrap_or_else(|| "default".to_string()));
            self.hide();
        }
    }

    pub fn handle_key(&mut self, key: crossterm::event::KeyEvent) -> bool {
        use crossterm::event::{KeyCode, KeyModifiers};
        if !self.visible {
            return false;
        }
        match key.code {
            KeyCode::Esc => self.hide(),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => self.hide(),
            KeyCode::Enter => self.accept(),
            KeyCode::Up => self.move_selection(-1),
            KeyCode::Down => self.move_selection(1),
            KeyCode::Home => {
                self.selected = 0;
                self.first_visible = 0;
            }
            KeyCode::End => {
                self.selected = self.levels.len().saturating_sub(1);
                self.first_visible = self.selected;
            }
            _ => {}
        }
        true
    }

    pub fn handle_mouse(&mut self, mouse: crossterm::event::MouseEvent) -> bool {
        use crossterm::event::{MouseButton, MouseEventKind};
        if !self.visible {
            return false;
        }
        match mouse.kind {
            MouseEventKind::ScrollUp => self.move_selection(-1),
            MouseEventKind::ScrollDown => self.move_selection(1),
            MouseEventKind::Down(MouseButton::Left) => {
                if !rect_contains(self.panel.get(), mouse.column, mouse.row) {
                    self.hide();
                    return true;
                }
                let (top, start, count) = self.rows.get();
                if mouse.row >= top && ((mouse.row - top) as usize) < count {
                    self.selected = start + (mouse.row - top) as usize;
                    self.accept();
                }
            }
            _ => {}
        }
        true
    }

    pub fn render(&self, area: RRect, buf: &mut Buffer) {
        if !self.visible {
            return;
        }
        let visible_count = self.levels.len().min(10);
        let panel = overlay::centered(
            area,
            40,
            30,
            60,
            visible_count as u16 + overlay::chrome_height(),
        );
        let inner = overlay::modal_frame(
            buf,
            panel,
            &format!("Thinking · {}", self.model),
            Some("↑/↓ choose · Enter set · Esc cancel"),
            Tone::Normal,
            &self.theme,
        );
        self.panel.set(panel);

        let rows_count = inner.height as usize;
        let start = self
            .first_visible
            .min(self.levels.len().saturating_sub(rows_count));
        let end = (start + rows_count).min(self.levels.len());
        self.rows.set((inner.y, start, end.saturating_sub(start)));
        let muted = self.theme.style(SemanticRole::CanvasMuted);
        let lines = self.levels[start..end]
            .iter()
            .enumerate()
            .map(|(offset, level)| {
                let index = start + offset;
                let name = level.as_deref().unwrap_or("default (model decides)");
                let current = level.as_deref() == self.current.as_deref()
                    || (level.is_none() && self.current.is_none());
                let suffix = if current { " (current)" } else { "" };
                overlay::selected_row(
                    vec![
                        Span::raw(name.to_string()),
                        Span::styled(suffix.to_string(), muted),
                    ],
                    inner.width as usize,
                    index == self.selected,
                    &self.theme,
                )
            })
            .collect::<Vec<_>>();
        Paragraph::new(lines)
            .alignment(Alignment::Left)
            .render(inner, buf);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn picker_selects_opaque_values_and_fits_reference_sizes() {
        let mut picker = ReasoningPicker::new(Theme::default_dark());
        picker.show("gateway/model", &["xhigh".into(), "max".into()], None);
        picker.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        picker.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(picker.take_selection().as_deref(), Some("xhigh"));

        picker.show(
            "gateway/model",
            &["xhigh".into(), "max".into()],
            Some("max"),
        );
        for (width, height) in [(80, 24), (120, 40)] {
            let backend = TestBackend::new(width, height);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| picker.render(frame.area(), frame.buffer_mut()))
                .unwrap();
            let output = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            assert!(output.contains("Thinking"));
            assert!(output.contains("xhigh"));
            assert!(output.contains("max"));
        }
    }
}
