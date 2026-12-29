//! UI Components — conversation, approval modal, todo panel, status bar, command palette, log tail, input composer, welcome screen, markdown, fleet view.

pub mod agent_report;
pub mod approval_modal;
pub mod command_palette;
pub mod config_modal;
pub mod conversation;
pub mod diff_view;
pub mod fleet_view;
pub mod header;
pub mod input_composer;
pub mod log_tail;
#[cfg(feature = "markdown")]
pub mod markdown;
pub mod model_picker;
pub mod overlay;
pub mod question_card;
pub mod reasoning_picker;
pub mod sessions_picker;
pub mod status_bar;
pub mod tier_picker;
pub mod todo_panel;
pub mod tool_summary;
pub mod welcome_screen;

pub use agent_report::AgentReportViewer;
pub use approval_modal::ApprovalModal;
pub use command_palette::{CommandAction, CommandPalette};
pub use config_modal::ConfiguredProviderInfo;
pub use config_modal::{ConfigModal, ConfigModalResult};
pub use conversation::{ConversationMouse, ConversationPane};
pub use fleet_view::FleetView;
pub use header::Header;
pub use input_composer::{ComposerMouse, ComposerStatus, ComposerSubmission, InputComposer};
pub use log_tail::{LogFilter, LogTailPanel};
#[cfg(feature = "markdown")]
pub use markdown::{RenderMode, render_markdown};
pub use model_picker::{ModelPicker, ModelSource};
pub use question_card::QuestionCard;
pub use reasoning_picker::ReasoningPicker;
pub use sessions_picker::SessionsPicker;
pub use status_bar::StatusBar;
pub use tier_picker::TierPicker;
pub use todo_panel::TodoPanel;
pub use welcome_screen::WelcomeScreen;

/// Whether the terminal cell (`x`, `y`) lies inside `r`. Used for mouse hit-testing.
pub(crate) fn rect_contains(r: ratatui::layout::Rect, x: u16, y: u16) -> bool {
    x >= r.x && x < r.x.saturating_add(r.width) && y >= r.y && y < r.y.saturating_add(r.height)
}

/// Braille spinner frames shared by every running indicator (~100 ms a frame).
pub(crate) const SPINNER: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// Draw a sidebar section over `area`: the canvas fill, then `title` in muted text followed
/// by a faint `─` rule on the first row. Returns the content rect below it, one column in
/// from either side.
pub(crate) fn section(
    buf: &mut ratatui::buffer::Buffer,
    area: ratatui::layout::Rect,
    title: &str,
    theme: &crate::ui::theme::Theme,
) -> ratatui::layout::Rect {
    use crate::ui::theme::SemanticRole;
    use ratatui::text::{Line, Span};
    use ratatui::widgets::Widget;
    let area = area.intersection(buf.area);
    buf.set_style(
        area,
        theme.style_bg(SemanticRole::CanvasFg, SemanticRole::CanvasBg),
    );
    if area.height == 0 || area.width < 2 {
        return ratatui::layout::Rect::new(area.x, area.y, 0, 0);
    }
    let inner_w = area.width - 2;
    let title_w = unicode_width::UnicodeWidthStr::width(title).min(inner_w as usize);
    let rule = (inner_w as usize).saturating_sub(title_w + 1);
    Line::from(vec![
        Span::styled(title.to_string(), theme.style(SemanticRole::CanvasMuted)),
        Span::raw(" "),
        Span::styled("─".repeat(rule), theme.style(SemanticRole::Faint)),
    ])
    .render(
        ratatui::layout::Rect::new(area.x + 1, area.y, inner_w, 1),
        buf,
    );
    ratatui::layout::Rect::new(area.x + 1, area.y + 1, inner_w, area.height - 1)
}

/// Lines moved per wheel notch in lists of single-line items.
pub(crate) const WHEEL_LINES: isize = 3;

/// Move a list selection by `delta`, clamped to `0..len`.
pub(crate) fn move_selection(state: &mut ratatui::widgets::ListState, len: usize, delta: isize) {
    if len == 0 {
        return;
    }
    let current = state.selected().unwrap_or(0) as isize;
    state.select(Some((current + delta).clamp(0, len as isize - 1) as usize));
}

/// `text` cut to `width` cells, ending in `…` when it was cut.
pub(crate) fn ellipsize(text: &str, width: usize) -> String {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    if text.width() <= width {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if used + w + 1 > width {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
    out
}

/// Wrap `text` into chunks of at most `width` characters, breaking on whitespace where possible.
pub(crate) fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    for raw in text.lines().chain(text.is_empty().then_some("")) {
        let mut current = String::new();
        for word in raw.split_inclusive(' ') {
            let mut word = word;
            while current.chars().count() + word.trim_end().chars().count() > width {
                if current.is_empty() {
                    let split = word
                        .char_indices()
                        .nth(width)
                        .map_or(word.len(), |(i, _)| i);
                    lines.push(word[..split].to_string());
                    word = &word[split..];
                    if word.is_empty() {
                        break;
                    }
                } else {
                    lines.push(std::mem::take(&mut current).trim_end().to_string());
                }
            }
            current.push_str(word);
        }
        lines.push(current.trim_end().to_string());
    }
    lines
}

/// Wrap one styled line to `width` cells on word boundaries, keeping each span's style.
///
/// The first `keep` spans (a role chip and its spacer) stay together on the first row.
/// Continuation rows are indented by `hang` cells, and long words are split. `\n` inside
/// a span forces a break.
pub(crate) fn wrap_line<'a>(
    line: ratatui::text::Line<'a>,
    width: usize,
    keep: usize,
    hang: usize,
) -> Vec<ratatui::text::Line<'a>> {
    use ratatui::style::Style;
    use ratatui::text::{Line, Span};
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

    let width = width.max(1);
    let hang = hang.min(width.saturating_sub(1));
    let line_style = line.style;
    let alignment = line.alignment;
    let mut rows: Vec<Vec<Span<'a>>> = vec![Vec::new()];
    let mut used = 0usize;

    let new_row = |rows: &mut Vec<Vec<Span<'a>>>, used: &mut usize| {
        rows.push(if hang > 0 {
            vec![Span::raw(" ".repeat(hang))]
        } else {
            Vec::new()
        });
        *used = hang;
    };
    let push = |rows: &mut Vec<Vec<Span<'a>>>, used: &mut usize, text: &str, style: Style| {
        *used += text.width();
        rows.last_mut()
            .unwrap()
            .push(Span::styled(text.to_string(), style));
    };

    for (i, span) in line.spans.into_iter().enumerate() {
        let style = span.style;
        if i < keep {
            push(&mut rows, &mut used, &span.content, style);
            continue;
        }
        for (n, part) in span.content.split('\n').enumerate() {
            if n > 0 {
                new_row(&mut rows, &mut used);
            }
            for token in part.split_inclusive(' ') {
                let word_w = token.trim_end_matches(' ').width();
                // A row that holds only its indent can't be wrapped any earlier.
                let at_start = used <= hang;
                if used + word_w > width && !at_start {
                    new_row(&mut rows, &mut used);
                }
                if token.trim_end_matches(' ').is_empty() && rows.len() > 1 && used <= hang {
                    continue; // no leading blanks on continuation rows
                }
                if used + word_w <= width {
                    let text = if used + token.width() > width {
                        token.trim_end_matches(' ')
                    } else {
                        token
                    };
                    push(&mut rows, &mut used, text, style);
                    continue;
                }
                // Longer than a whole row: split it by characters.
                let mut chunk = String::new();
                let mut chunk_w = 0;
                for ch in token.chars() {
                    let w = ch.width().unwrap_or(0);
                    if used + chunk_w + w > width && !chunk.is_empty() {
                        push(&mut rows, &mut used, &chunk, style);
                        chunk.clear();
                        chunk_w = 0;
                        new_row(&mut rows, &mut used);
                    }
                    chunk.push(ch);
                    chunk_w += w;
                }
                if !chunk.is_empty() {
                    push(&mut rows, &mut used, &chunk, style);
                }
            }
        }
    }

    rows.into_iter()
        .map(|spans| {
            let mut l = Line::from(spans);
            l.style = line_style;
            l.alignment = alignment;
            l
        })
        .collect()
}

/// On-screen item rows of a list widget, recorded at render time for mouse hit-testing.
#[derive(Debug, Default, Clone)]
pub(crate) struct ListHits {
    area: ratatui::layout::Rect,
    /// (item index, first screen row, visible height, hidden lines above the first row)
    rows: Vec<(usize, u16, u16, u16)>,
}

impl ListHits {
    /// Record the visible items given the list's content `area`, the rendered scroll
    /// `offset` and every item's height.
    pub fn record(
        &mut self,
        area: ratatui::layout::Rect,
        offset: usize,
        heights: impl IntoIterator<Item = usize>,
    ) {
        self.area = area;
        self.rows.clear();
        let end = area.y.saturating_add(area.height);
        let mut y = area.y;
        for (idx, height) in heights.into_iter().enumerate().skip(offset) {
            if y >= end {
                break;
            }
            let height = (height as u16).max(1);
            self.rows.push((idx, y, height.min(end - y), 0));
            y = y.saturating_add(height);
        }
    }

    /// Like [`record`](Self::record) for a list scrolled by whole rows: `scroll` rows of
    /// the stacked items are above `area`, so the first visible item may be cut at the top.
    /// Zero-height items have no hit region, but retain their item index.
    pub fn record_scrolled(
        &mut self,
        area: ratatui::layout::Rect,
        scroll: usize,
        heights: impl IntoIterator<Item = usize>,
    ) {
        self.area = area;
        self.rows.clear();
        let end = scroll + area.height as usize;
        let mut start = 0;
        for (idx, height) in heights.into_iter().enumerate() {
            let (from, to) = (start.max(scroll), (start + height).min(end));
            if from < to {
                self.rows.push((
                    idx,
                    area.y + (from - scroll) as u16,
                    (to - from) as u16,
                    (from - start) as u16,
                ));
            }
            start += height;
            if start >= end {
                break;
            }
        }
    }

    /// Forget all regions (the widget is not on screen).
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Mark the whole `area` as hit-testable without any item rows.
    pub fn set_area(&mut self, area: ratatui::layout::Rect) {
        self.area = area;
        self.rows.clear();
    }

    /// Whether the cell is inside the widget.
    pub fn contains(&self, x: u16, y: u16) -> bool {
        rect_contains(self.area, x, y)
    }

    /// The item under the cell and the line within that item.
    pub fn item_at(&self, x: u16, y: u16) -> Option<(usize, u16)> {
        if !self.contains(x, y) {
            return None;
        }
        self.rows
            .iter()
            .find(|(_, top, h, _)| y >= *top && y < top + h)
            .map(|(idx, top, _, hidden)| (*idx, y - top + hidden))
    }
}

#[cfg(test)]
pub(crate) mod test_util {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

    pub fn click(column: u16, row: u16) -> MouseEvent {
        mouse(MouseEventKind::Down(MouseButton::Left), column, row)
    }

    pub fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// The buffer's symbols, one line per row with trailing blanks trimmed. The cells a
    /// wide character covers are skipped so the text reads as it does on screen.
    pub fn buffer_text(buf: &ratatui::buffer::Buffer) -> String {
        use unicode_width::UnicodeWidthStr;
        let area = buf.area;
        let mut rows = Vec::with_capacity(usize::from(area.height));
        for y in area.top()..area.bottom() {
            let mut row = String::new();
            let mut x = area.left();
            while x < area.right() {
                let symbol = buf[(x, y)].symbol();
                row.push_str(symbol);
                x += u16::try_from(symbol.width()).unwrap_or(1).max(1);
            }
            rows.push(row.trim_end().to_string());
        }
        rows.join("\n") + "\n"
    }

    /// Compare `actual` with `src/ui/golden/{name}.txt`. With `OKEANOS_UPDATE_GOLDEN=1`
    /// the file is rewritten instead.
    pub fn assert_golden(name: &str, actual: &str) {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/ui/golden")
            .join(format!("{name}.txt"));
        if std::env::var_os("OKEANOS_UPDATE_GOLDEN").is_some_and(|v| v == "1") {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, actual).unwrap();
            return;
        }
        let expected = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| {
                panic!(
                    "missing golden frame {}: {e}; run with OKEANOS_UPDATE_GOLDEN=1",
                    path.display()
                )
            })
            .replace("\r\n", "\n");
        assert!(
            expected == actual,
            "golden frame {name} changed; rerun with OKEANOS_UPDATE_GOLDEN=1 if intended.\n\
             --- expected\n{expected}\n--- actual\n{actual}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;

    #[test]
    fn wrap_text_breaks_on_words_and_splits_long_words() {
        assert_eq!(wrap_text("aaa bbb ccc", 7), ["aaa bbb", "ccc"]);
        assert_eq!(wrap_text("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        assert_eq!(wrap_text("", 5), [""]);
        assert_eq!(wrap_text("one\ntwo", 10), ["one", "two"]);
    }

    #[test]
    fn list_hits_maps_cells_to_items_and_lines() {
        let mut hits = ListHits::default();
        // Items of height 1, 3, 2 with the first one scrolled off.
        hits.record(Rect::new(5, 10, 20, 4), 1, [1, 3, 2]);

        assert_eq!(hits.item_at(5, 10), Some((1, 0)));
        assert_eq!(hits.item_at(5, 12), Some((1, 2)));
        assert_eq!(hits.item_at(24, 13), Some((2, 0)));
        // Outside the area.
        assert_eq!(hits.item_at(4, 10), None);
        assert_eq!(hits.item_at(5, 14), None);

        hits.clear();
        assert!(!hits.contains(5, 10));
    }

    #[test]
    fn list_hits_scrolled_by_rows_keeps_the_cut_item_line_numbers() {
        let mut hits = ListHits::default();
        // Items of height 1, 4, 2 stacked; 3 rows scrolled off, so the second item
        // shows only its last line and the third follows.
        hits.record_scrolled(Rect::new(0, 5, 20, 3), 4, [1, 4, 2]);

        assert_eq!(hits.item_at(0, 5), Some((1, 3)));
        assert_eq!(hits.item_at(0, 6), Some((2, 0)));
        assert_eq!(hits.item_at(0, 7), Some((2, 1)));
        assert_eq!(hits.item_at(0, 8), None);
    }

    #[test]
    fn move_selection_clamps() {
        let mut state = ratatui::widgets::ListState::default();
        move_selection(&mut state, 3, 5);
        assert_eq!(state.selected(), Some(2));
        move_selection(&mut state, 3, -9);
        assert_eq!(state.selected(), Some(0));
    }
}
