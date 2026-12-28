//! Session navigation and explicit workspace choices.

use crate::ui::components::overlay::{self, Tone};
use crate::ui::theme::{SemanticRole, Theme};
use crossterm::event::{KeyCode, KeyEvent, MouseButton};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    text::{Line, Span},
    widgets::{Paragraph, Widget},
};
use std::cell::Cell;

pub struct TabDialog {
    pub title: String,
    pub message: String,
    pub options: Vec<String>,
    pub selected: usize,
    pub result: Option<Option<usize>>,
    scroll: u16,
    options_area: Cell<Rect>,
}

impl TabDialog {
    pub fn new(title: &str, message: String, options: &[&str]) -> Self {
        Self {
            title: title.into(),
            message,
            options: options.iter().map(|option| (*option).into()).collect(),
            selected: 0,
            result: None,
            scroll: 0,
            options_area: Cell::new(Rect::default()),
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => self.result = Some(None),
            KeyCode::Up => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Tab => {
                self.selected = (self.selected + 1) % self.options.len()
            }
            KeyCode::Enter => self.result = Some(Some(self.selected)),
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(5),
            KeyCode::PageDown => self.scroll = self.scroll.saturating_add(5),
            _ => {}
        }
    }

    /// Handle a mouse event. Left click on an option selects it; wheel scrolls.
    pub fn handle_mouse(&mut self, mouse: crossterm::event::MouseEvent) -> bool {
        use crossterm::event::MouseEventKind;
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let area = self.options_area.get();
                if crate::ui::components::rect_contains(area, mouse.column, mouse.row) {
                    let idx = (mouse.row - area.y) as usize;
                    if idx < self.options.len() {
                        self.selected = idx;
                        self.result = Some(Some(idx));
                    }
                }
                true
            }
            MouseEventKind::ScrollUp => {
                self.scroll = self.scroll.saturating_sub(1);
                true
            }
            MouseEventKind::ScrollDown => {
                self.scroll = self.scroll.saturating_add(1);
                true
            }
            _ => false,
        }
    }

    pub fn render(&self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        overlay::dim_backdrop(buf, area, theme);
        let panel = overlay::centered(area, 85, 40, 100, area.height.min(16));
        let inner = overlay::modal_frame(
            buf,
            panel,
            &self.title,
            Some("Up/Down choose | PgUp/PgDn scroll | Enter | Esc"),
            Tone::Normal,
            theme,
        );
        let option_height = (self.options.len() as u16).min(inner.height);
        let message_height = inner.height.saturating_sub(option_height);
        let message_area = Rect::new(inner.x, inner.y, inner.width, message_height);
        let options_area = Rect::new(
            inner.x,
            inner.y + message_height,
            inner.width,
            option_height,
        );
        Paragraph::new(self.message.as_str())
            .wrap(ratatui::widgets::Wrap { trim: false })
            .scroll((self.scroll, 0))
            .render(message_area, buf);
        let options: Vec<Line> = self
            .options
            .iter()
            .enumerate()
            .map(|(index, option)| {
                overlay::selected_row(
                    vec![Span::styled(
                        option.clone(),
                        theme.style(SemanticRole::CanvasFg),
                    )],
                    inner.width as usize,
                    index == self.selected,
                    theme,
                )
            })
            .collect();
        Paragraph::new(options).render(options_area, buf);

        self.options_area.set(options_area);
    }
}

pub fn render_strip(
    labels: &[String],
    selected: usize,
    area: Rect,
    buf: &mut Buffer,
    theme: &Theme,
) {
    if area.width < 100 {
        let label = labels.get(selected).map_or("Session", String::as_str);
        let attention = labels
            .iter()
            .enumerate()
            .filter(|(index, label)| {
                *index != selected && (label.starts_with('!') || label.starts_with('?'))
            })
            .count();
        let attention = if attention > 0 {
            format!(" !{attention}")
        } else {
            String::new()
        };
        let text = format!(
            " {}  [{}/{}]{}  Ctrl+Tab switch | /tabs | Ctrl+N new",
            label,
            selected + 1,
            labels.len(),
            attention,
        );
        Line::from(Span::styled(
            crate::ui::components::ellipsize(&text, area.width as usize),
            theme.style(SemanticRole::Accent),
        ))
        .render(area, buf);
        return;
    }

    let width = (area.width as usize / (labels.len() + 1)).clamp(4, 24);
    let mut spans = Vec::new();
    for (index, label) in labels.iter().enumerate() {
        let text = crate::ui::components::ellipsize(label, width.saturating_sub(2));
        let role = if index == selected {
            SemanticRole::Accent
        } else {
            SemanticRole::CanvasMuted
        };
        let style = if index == selected {
            theme.style_bg(role, SemanticRole::Selection)
        } else {
            theme.style(role)
        };
        spans.push(Span::styled(
            format!("{text:<pad$}", pad = width.saturating_sub(2)),
            style,
        ));
        spans.push(Span::styled(" ×", style));
    }
    spans.push(Span::styled(" + ", theme.style(SemanticRole::Accent)));
    Line::from(spans).render(area, buf);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::components::test_util::{assert_golden, buffer_text};

    #[test]
    fn live_tabs_golden_frames_at_both_sizes_and_in_both_themes() {
        for (width, height) in [(80, 24), (120, 40)] {
            for theme in [Theme::default_dark(), Theme::default_light()] {
                let area = Rect::new(0, 0, width, height);
                let mut buffer = Buffer::empty(area);
                render_strip(
                    &["● Running".into(), "? Question".into(), "✓ Finished".into()],
                    1,
                    Rect::new(0, 1, width, 1),
                    &mut buffer,
                    &theme,
                );
                let text = buffer_text(&buffer);
                assert!(text.contains("? Question"));
                assert_golden(&format!("live_tabs_{width}x{height}"), &text);
            }
        }
    }

    #[test]
    fn workspace_dialog_requires_explicit_acceptance_and_esc_cancels() {
        let mut dialog = TabDialog::new(
            "New session",
            "Shared edits can conflict".into(),
            &["Isolated", "Shared"],
        );
        assert!(dialog.result.is_none());
        dialog.handle_key(KeyEvent::new(
            KeyCode::Down,
            crossterm::event::KeyModifiers::NONE,
        ));
        dialog.handle_key(KeyEvent::new(
            KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert_eq!(dialog.result, Some(Some(1)));
        dialog.handle_key(KeyEvent::new(
            KeyCode::Esc,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert_eq!(dialog.result, Some(None));
    }

    #[test]
    fn dialog_clicks_only_confirm_inside_option_bounds_after_render_and_resize() {
        use crate::ui::components::test_util::mouse;
        use crossterm::event::MouseEventKind;
        let mut dialog = TabDialog::new(
            "Close session",
            "Keep or remove workspace".into(),
            &["Keep", "Remove", "Cancel"],
        );
        for (width, height) in [(120, 40), (80, 24)] {
            let area = Rect::new(0, 0, width, height);
            dialog.result = None;
            dialog.render(area, &mut Buffer::empty(area), &Theme::default_dark());
            let options = dialog.options_area.get();
            for (x, y) in [
                (options.x - 1, options.y),
                (options.right(), options.y),
                (options.x, options.y - 1),
                (options.x, options.bottom()),
            ] {
                dialog.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), x, y));
                assert!(dialog.result.is_none());
            }
            dialog.handle_mouse(mouse(
                MouseEventKind::Down(MouseButton::Left),
                options.x,
                options.y + 1,
            ));
            assert_eq!(dialog.result, Some(Some(1)));
        }
    }
    #[test]
    fn narrow_strip_reports_background_attention() {
        let area = Rect::new(0, 0, 80, 1);
        let mut buffer = Buffer::empty(area);
        render_strip(
            &["● Active".into(), "? Question".into(), "! Approval".into()],
            0,
            area,
            &mut buffer,
            &Theme::default_dark(),
        );
        assert!(buffer_text(&buffer).contains("!2"));
    }

    #[test]
    fn long_notice_keeps_confirmation_visible_and_can_scroll() {
        let area = Rect::new(0, 0, 80, 24);
        let mut dialog = TabDialog::new(
            "Workspace retained",
            (0..20).map(|i| format!("detail {i}\n")).collect(),
            &["OK"],
        );
        let mut buffer = Buffer::empty(area);
        dialog.render(area, &mut buffer, &Theme::default_dark());
        assert!(buffer_text(&buffer).contains("OK"));
        dialog.handle_key(KeyEvent::new(
            KeyCode::PageDown,
            crossterm::event::KeyModifiers::NONE,
        ));
        dialog.render(area, &mut buffer, &Theme::default_dark());
        assert!(buffer_text(&buffer).contains("detail 5"));
    }
}
