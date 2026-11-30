//! UI Components — conversation, tool panel, approval modal, todo panel, status bar, command palette, log tail, input composer, welcome screen, markdown, fleet view.

pub mod approval_modal;
pub mod command_palette;
pub mod config_modal;
pub mod conversation;
pub mod fleet_view;
pub mod input_composer;
pub mod log_tail;
#[cfg(feature = "markdown")]
pub mod markdown;
pub mod status_bar;
pub mod todo_panel;
pub mod tool_panel;
pub mod welcome_screen;

pub use approval_modal::ApprovalModal;
pub use command_palette::{CommandAction, CommandPalette};
pub use config_modal::{ConfigModal, ConfigModalResult};
pub use conversation::ConversationPane;
pub use fleet_view::FleetView;
pub use input_composer::{ComposerMouse, ComposerStatus, InputComposer};
pub use log_tail::{LogFilter, LogTailPanel};
#[cfg(feature = "markdown")]
pub use markdown::{RenderMode, render_markdown};
pub use status_bar::StatusBar;
pub use todo_panel::TodoPanel;
pub use tool_panel::ToolPanel;
pub use welcome_screen::WelcomeScreen;

/// Whether the terminal cell (`x`, `y`) lies inside `r`. Used for mouse hit-testing.
pub(crate) fn rect_contains(r: ratatui::layout::Rect, x: u16, y: u16) -> bool {
    x >= r.x && x < r.x.saturating_add(r.width) && y >= r.y && y < r.y.saturating_add(r.height)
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

/// On-screen item rows of a list widget, recorded at render time for mouse hit-testing.
#[derive(Debug, Default, Clone)]
pub(crate) struct ListHits {
    area: ratatui::layout::Rect,
    /// (item index, first screen row, visible height)
    rows: Vec<(usize, u16, u16)>,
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
            self.rows.push((idx, y, height.min(end - y)));
            y = y.saturating_add(height);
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
            .find(|(_, top, h)| y >= *top && y < top + h)
            .map(|(idx, top, _)| (*idx, y - top))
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
    fn move_selection_clamps() {
        let mut state = ratatui::widgets::ListState::default();
        move_selection(&mut state, 3, 5);
        assert_eq!(state.selected(), Some(2));
        move_selection(&mut state, 3, -9);
        assert_eq!(state.selected(), Some(0));
    }
}
