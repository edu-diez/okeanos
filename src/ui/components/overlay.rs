//! Shared overlay chrome per tui-design.md §4 (modal layer): the dimmed backdrop, the one
//! frame every overlay uses, centering, and the selected-row style of every list.

use crate::ui::theme::{SemanticRole, Theme};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Padding, Widget},
};
use unicode_width::UnicodeWidthStr;

/// Rows of padding inside an overlay frame, above and below the content.
pub const PAD_Y: u16 = 1;

/// Marker of the selected row; unselected rows get [`UNSELECTED`] so text never shifts.
pub const MARKER: &str = "▸ ";
pub const UNSELECTED: &str = "  ";

/// Color of an overlay's frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Normal,
    Warn,
    Error,
}

/// Columns of padding inside an overlay frame, left and right of the content.
pub fn pad_x(theme: &Theme) -> u16 {
    theme.spacing.modal_pad
}

/// Columns an overlay's frame and padding take from its width.
pub fn chrome_width(theme: &Theme) -> u16 {
    2 + 2 * pad_x(theme)
}

/// Rows an overlay's frame and padding take from its height.
pub const fn chrome_height() -> u16 {
    2 + 2 * PAD_Y
}

/// A `w_pct`% wide panel clamped to `min_w..=max_w` and `h` rows, centered in `area` and
/// never larger than it.
pub fn centered(area: Rect, w_pct: u16, min_w: u16, max_w: u16, h: u16) -> Rect {
    let w = (u32::from(area.width) * u32::from(w_pct) / 100) as u16;
    let w = w.clamp(min_w, max_w.max(min_w)).min(area.width);
    let h = h.min(area.height);
    Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    )
}

/// Recede everything already drawn in `area`: muted text on the canvas, without modifiers.
pub fn dim_backdrop(buf: &mut Buffer, area: Rect, theme: &Theme) {
    let area = area.intersection(buf.area);
    buf.set_style(
        area,
        Style::default()
            .fg(theme.color(SemanticRole::CanvasMuted))
            .bg(theme.color(SemanticRole::CanvasBg))
            .remove_modifier(Modifier::all()),
    );
}

/// Draw the overlay frame over `area` and return the padded content rect: the theme's frame
/// in the tone's color on the surface fill, `title` at the top left and `hint` right-aligned
/// in the bottom border.
pub fn modal_frame(
    buf: &mut Buffer,
    area: Rect,
    title: &str,
    hint: Option<&str>,
    tone: Tone,
    theme: &Theme,
) -> Rect {
    Clear.render(area, buf);
    let border = match tone {
        Tone::Normal => SemanticRole::CanvasBorder,
        Tone::Warn => SemanticRole::Warn,
        Tone::Error => SemanticRole::Error,
    };
    let pad = pad_x(theme);
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_set(theme.border_set())
        .border_style(theme.style(border))
        .style(theme.style_bg(SemanticRole::CanvasFg, SemanticRole::Surface))
        .padding(Padding::new(pad, pad, PAD_Y, PAD_Y));
    if !title.is_empty() {
        block = block.title(Line::from(Span::styled(
            format!(" {title} "),
            theme.style(SemanticRole::CanvasFg),
        )));
    }
    if let Some(hint) = hint.filter(|hint| !hint.is_empty()) {
        block = block.title_bottom(
            Line::from(Span::styled(
                format!(" {hint} "),
                theme.style(SemanticRole::CanvasMuted),
            ))
            .right_aligned(),
        );
    }
    let inner = block.inner(area);
    block.render(area, buf);
    inner
}

/// A list row: selected rows get the accent marker, foreground text and the selection
/// background padded to `width`; other rows are indented to the same text column.
pub fn selected_row<'a>(
    content: Vec<Span<'a>>,
    width: usize,
    selected: bool,
    theme: &Theme,
) -> Line<'a> {
    if !selected {
        let mut spans = vec![Span::raw(UNSELECTED)];
        spans.extend(content);
        return Line::from(spans);
    }
    let mut spans = vec![Span::styled(MARKER, theme.style(SemanticRole::Accent))];
    spans.extend(content);
    let used: usize = spans.iter().map(|s| s.content.width()).sum();
    if used < width {
        spans.push(Span::raw(" ".repeat(width - used)));
    }
    Line::from(spans).style(selection_style(theme))
}

/// Base style of a selected row: foreground text on the selection background.
pub fn selection_style(theme: &Theme) -> Style {
    theme.style_bg(SemanticRole::CanvasFg, SemanticRole::Selection)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row_text(buf: &Buffer, y: u16) -> String {
        (buf.area.x..buf.area.right())
            .map(|x| buf[(x, y)].symbol())
            .collect()
    }

    #[test]
    fn centered_clamps_to_bounds_and_area() {
        let area = Rect::new(0, 0, 80, 24);
        assert_eq!(centered(area, 50, 30, 60, 10), Rect::new(20, 7, 40, 10));
        assert_eq!(centered(area, 10, 30, 60, 10).width, 30);
        assert_eq!(centered(area, 100, 30, 60, 10).width, 60);
        assert_eq!(centered(area, 100, 30, 200, 40), area);
    }

    #[test]
    fn dim_backdrop_mutes_text_without_changing_it() {
        let theme = Theme::default_dark();
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 2));
        buf.set_string(
            0,
            0,
            "hello",
            theme
                .style(SemanticRole::Error)
                .add_modifier(Modifier::BOLD),
        );
        let area = buf.area;
        dim_backdrop(&mut buf, area, &theme);
        assert_eq!(row_text(&buf, 0), "hello     ");
        let cell = &buf[(0, 0)];
        assert_eq!(cell.fg, theme.color(SemanticRole::CanvasMuted));
        assert_eq!(cell.bg, theme.color(SemanticRole::CanvasBg));
        assert!(!cell.modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn modal_frame_draws_title_hint_and_pads_content() {
        let theme = Theme::default_dark();
        let area = Rect::new(0, 0, 30, 8);
        let mut buf = Buffer::empty(area);
        let inner = modal_frame(
            &mut buf,
            area,
            "Pick",
            Some("Esc close"),
            Tone::Normal,
            &theme,
        );
        assert_eq!(inner, Rect::new(3, 2, 24, 4));
        assert!(
            row_text(&buf, 0).starts_with("╭ Pick ─"),
            "{:?}",
            row_text(&buf, 0)
        );
        assert!(
            row_text(&buf, 7).ends_with("─ Esc close ╯"),
            "{:?}",
            row_text(&buf, 7)
        );
        assert_eq!(buf[(5, 3)].bg, theme.color(SemanticRole::Surface));
        assert_eq!(buf[(0, 3)].fg, theme.color(SemanticRole::CanvasBorder));

        let mut ascii = (*theme).clone();
        ascii.frames.style = "ascii".into();
        let mut buf = Buffer::empty(area);
        modal_frame(&mut buf, area, "", None, Tone::Warn, &ascii);
        assert_eq!(row_text(&buf, 0), format!("+{}+", "-".repeat(28)));
        assert_eq!(buf[(0, 1)].fg, theme.color(SemanticRole::Warn));
    }

    #[test]
    fn selected_row_marks_without_shifting_text() {
        let theme = Theme::default_dark();
        let content = || vec![Span::raw("alpha")];
        let plain = selected_row(content(), 12, false, &theme);
        let chosen = selected_row(content(), 12, true, &theme);
        assert_eq!(plain.to_string(), "  alpha");
        assert_eq!(chosen.to_string(), "▸ alpha     ");
        assert_eq!(chosen.width(), 12);
        assert_eq!(chosen.style.bg, Some(theme.color(SemanticRole::Selection)));
        assert_eq!(
            chosen.spans[0].style.fg,
            Some(theme.color(SemanticRole::Accent))
        );
    }
}
