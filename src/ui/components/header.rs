//! Header row per tui-design.md §4: wordmark on the left; mode, connection dot and the
//! sidebar chip on the right.

use crate::ui::theme::{SemanticRole, Theme};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    text::{Line, Span},
    widgets::Widget,
};
use std::sync::Arc;
use unicode_width::UnicodeWidthStr;

#[derive(Debug)]
pub struct Header {
    theme: Arc<Theme>,
    connected: bool,
    chip_hit: Rect,
}

impl Header {
    pub fn new(theme: Arc<Theme>) -> Self {
        Self {
            theme,
            connected: false,
            chip_hit: Rect::default(),
        }
    }

    pub fn set_theme(&mut self, theme: Arc<Theme>) {
        self.theme = theme;
    }

    /// Whether a provider is configured (the connection dot).
    pub fn set_connected(&mut self, connected: bool) {
        self.connected = connected;
    }

    /// Where the sidebar chip was drawn last frame (empty when it was not).
    pub fn sidebar_chip(&self) -> Rect {
        self.chip_hit
    }

    /// `sidebar` is `None` where the sidebar is unavailable, else whether it is open.
    pub fn render(&mut self, area: Rect, buf: &mut Buffer, sidebar: Option<bool>) {
        self.chip_hit = Rect::default();
        buf.set_style(area, self.theme.style(SemanticRole::CanvasBg));
        if area.height == 0 {
            return;
        }
        let muted = self.theme.style(SemanticRole::CanvasMuted);
        let (dot, dot_role) = if self.connected {
            ("●", SemanticRole::Ok)
        } else {
            ("○", SemanticRole::CanvasMuted)
        };
        let mut right = vec![
            Span::styled("interactive ", muted),
            Span::styled(dot, self.theme.style(dot_role)),
        ];
        let chip = sidebar.map(|open| {
            if open {
                "≡ sidebar ✓"
            } else {
                "≡ sidebar"
            }
        });
        if let Some(chip) = chip {
            right.push(Span::raw("  "));
            right.push(Span::styled(chip, self.theme.style(SemanticRole::Accent)));
        }
        right.push(Span::raw(" "));
        let right_width: usize = right.iter().map(Span::width).sum();

        Line::from(vec![
            Span::raw(" "),
            Span::styled("◆ okeanos", self.theme.style(SemanticRole::Accent)),
        ])
        .render(area, buf);

        let width = area.width as usize;
        if right_width <= width {
            let x = area.x + (width - right_width) as u16;
            Line::from(right).render(Rect::new(x, area.y, right_width as u16, 1), buf);
            if let Some(chip) = chip {
                let chip_x = area.x + (width - 1 - chip.width()) as u16;
                self.chip_hit = Rect::new(chip_x, area.y, chip.width() as u16, 1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rendered(header: &mut Header, width: u16, sidebar: Option<bool>) -> String {
        let area = Rect::new(0, 0, width, 1);
        let mut buf = Buffer::empty(area);
        header.render(area, &mut buf, sidebar);
        (0..width).map(|x| buf[(x, 0)].symbol()).collect()
    }

    #[test]
    fn shows_wordmark_mode_dot_and_chip() {
        let mut h = Header::new(Theme::default_dark());
        let row = rendered(&mut h, 80, Some(false));
        assert!(row.starts_with(" ◆ okeanos "), "{row:?}");
        assert!(row.ends_with("interactive ○  ≡ sidebar "), "{row:?}");
        let chip = h.sidebar_chip();
        let text: String = (chip.x..chip.right())
            .map(|x| row.chars().nth(x as usize).unwrap())
            .collect();
        assert_eq!(text, "≡ sidebar");

        h.set_connected(true);
        let row = rendered(&mut h, 80, Some(true));
        assert!(row.ends_with("interactive ●  ≡ sidebar ✓ "), "{row:?}");
    }

    #[test]
    fn no_chip_where_the_sidebar_is_unavailable() {
        let mut h = Header::new(Theme::default_dark());
        let row = rendered(&mut h, 60, None);
        assert!(row.trim_end().ends_with("interactive ○"), "{row:?}");
        assert_eq!(h.sidebar_chip(), Rect::default());
    }
}
