//! Responsive layout grid per tui-design.md §4.
//!
//! Grid unit: 1 terminal character cell. The right rail stays beside the
//! conversation when space allows and is otherwise hidden.

use crate::ui::theme::Theme;
pub use ratatui::layout::{Constraint, Direction, Layout, Rect};

/// Layout mode based on terminal size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutMode {
    /// Minimum: single column, right rail hidden.
    Minimum,
    /// < 100 cols: narrow, right rail collapses
    Narrow,
    /// < 40 rows: short, narrow right rail beside the conversation.
    Short,
    /// 120×40 comfortable: conversation, narrow right rail and status bar.
    Comfortable,
}

/// Region identifiers for layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Region {
    Header,
    Conversation,
    RightRail,
    StatusBar,
    Modal,
    CommandPalette,
}

/// Calculated layout rectangles for each region.
#[derive(Debug, Clone)]
pub struct LayoutRects {
    pub header: Rect,
    pub conversation: Rect,
    /// The open sidebar, including its one-column divider on the left.
    pub right_rail: Option<Rect>,
    /// Whether the terminal is large enough for the sidebar (its header chip is shown).
    pub sidebar_available: bool,
    pub status_bar: Rect,
    pub modal: Rect,
    pub command_palette: Rect,
    pub mode: LayoutMode,
}

impl LayoutRects {
    /// Calculate layout for the given terminal size and theme.
    pub fn new(area: Rect, theme: &Theme) -> Self {
        Self::with_sidebar(area, theme, false)
    }

    /// Calculate the layout with an optional, user-opened sidebar.
    pub fn with_sidebar(area: Rect, theme: &Theme, sidebar_open: bool) -> Self {
        let mode = Self::determine_mode(area, theme);
        let (header, conversation, right_rail, status_bar) =
            Self::calculate_main_regions(area, theme, mode, sidebar_open);
        let sidebar_available = matches!(mode, LayoutMode::Comfortable | LayoutMode::Short);

        // Modal is centered overlay
        let modal = Self::centered_rect(80, 50, area);
        // Command palette at center-bottom
        let command_palette = Self::command_palette_rect(area);

        Self {
            header,
            conversation,
            right_rail,
            sidebar_available,
            status_bar,
            modal,
            command_palette,
            mode,
        }
    }

    /// Determine layout mode from terminal size.
    fn determine_mode(area: Rect, theme: &Theme) -> LayoutMode {
        let width = area.width;
        let height = area.height;

        // Check for minimum breakpoint first (80x24)
        if width <= theme.breakpoints.width_min || height <= theme.breakpoints.height_min {
            LayoutMode::Minimum
        } else if width < 100 {
            LayoutMode::Narrow
        } else if height < 40 {
            LayoutMode::Short
        } else if theme.is_comfortable(width, height) {
            LayoutMode::Comfortable
        } else {
            LayoutMode::Minimum
        }
    }

    /// Calculate main layout regions based on mode.
    fn calculate_main_regions(
        area: Rect,
        _theme: &Theme,
        mode: LayoutMode,
        sidebar_open: bool,
    ) -> (Rect, Rect, Option<Rect>, Rect) {
        let status_bar_height = 1;

        match mode {
            LayoutMode::Comfortable | LayoutMode::Short if sidebar_open => {
                let main_layout = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(1),                 // Header
                        Constraint::Min(10), // Conversation + Right Rail (split horizontally)
                        Constraint::Length(status_bar_height), // Status bar
                    ])
                    .split(area);

                // Keep the rail slim even on very wide terminals.
                let middle_layout = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([
                        Constraint::Min(70),
                        Constraint::Length((area.width / 4).clamp(25, 36)),
                    ])
                    .split(main_layout[1]);

                (
                    main_layout[0],
                    middle_layout[0],
                    Some(middle_layout[1]),
                    main_layout[2],
                )
            }
            LayoutMode::Comfortable
            | LayoutMode::Short
            | LayoutMode::Minimum
            | LayoutMode::Narrow => {
                // Single column: header (1), conversation (rest), status bar (1).
                let constraints = vec![
                    Constraint::Length(1),                 // Header
                    Constraint::Min(5),                    // Conversation
                    Constraint::Length(status_bar_height), // Status bar
                ];

                let layout = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints(constraints)
                    .split(area);

                (layout[0], layout[1], None, layout[2])
            }
        }
    }

    /// The composer's height on screen, leaving 3 pane rows and a blank row above it.
    pub fn composer_height(&self, required: u16) -> u16 {
        required.min(self.conversation.height.saturating_sub(4))
    }

    /// `region` (the conversation or the rail) ending one blank row before the composer.
    pub fn above_composer(region: Rect, height: u16) -> Rect {
        Rect {
            height: region.height.saturating_sub(height).saturating_sub(1),
            ..region
        }
    }

    /// The composer's area: full width, right above the status bar.
    pub fn composer_area(&self, height: u16) -> Rect {
        Rect {
            x: self.status_bar.x,
            y: self.status_bar.y.saturating_sub(height),
            width: self.status_bar.width,
            height,
        }
    }

    /// Create a centered rectangle (percentage of parent).
    fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
        let popup_layout = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Percentage((100 - percent_y) / 2),
                Constraint::Percentage(percent_y),
                Constraint::Percentage((100 - percent_y) / 2),
            ])
            .split(r);

        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage((100 - percent_x) / 2),
                Constraint::Percentage(percent_x),
                Constraint::Percentage((100 - percent_x) / 2),
            ])
            .split(popup_layout[1])[1]
    }

    /// Command palette rect: centered horizontally, bottom-third vertically.
    fn command_palette_rect(r: Rect) -> Rect {
        let height = (r.height as f32 * 0.4).ceil() as u16;
        let vertical = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(height)])
            .split(r);

        let _width = (r.width as f32 * 0.8).ceil() as u16;
        let horizontal = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage((100 - 80) / 2),
                Constraint::Percentage(80),
                Constraint::Percentage((100 - 80) / 2),
            ])
            .split(vertical[1]);

        horizontal[1]
    }

    /// Get a region rect by identifier.
    pub fn region(&self, region: Region) -> Rect {
        match region {
            Region::Header => self.header,
            Region::Conversation => self.conversation,
            Region::RightRail => self.right_rail.unwrap_or(self.conversation),
            Region::StatusBar => self.status_bar,
            Region::Modal => self.modal,
            Region::CommandPalette => self.command_palette,
        }
    }

    /// Check if right rail is visible.
    pub fn has_right_rail(&self) -> bool {
        self.right_rail.is_some()
    }

    /// Get the conversation area.
    pub fn conversation_area(&self) -> Rect {
        self.conversation
    }

    /// Get the right rail area, or an empty rectangle when hidden.
    pub fn right_rail_area(&self) -> Rect {
        self.right_rail.unwrap_or_default()
    }
}

/// Helper for splitting a region into sub-regions (e.g., right rail tabs).
pub fn split_right_rail(area: Rect, tab_count: usize) -> Vec<Rect> {
    if tab_count == 0 {
        return vec![];
    }
    let constraints: Vec<Constraint> = (0..tab_count)
        .map(|_| Constraint::Percentage(100 / tab_count as u16))
        .collect();
    Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(area)
        .to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::theme::Theme;

    #[test]
    fn test_layout_modes() {
        let theme = Theme::default_dark();

        // Comfortable: 120x40
        let area = Rect::new(0, 0, 120, 40);
        let layout = LayoutRects::new(area, &theme);
        assert_eq!(layout.mode, LayoutMode::Comfortable);
        assert!(!layout.has_right_rail());
        assert!(layout.sidebar_available);
        assert_eq!(layout.conversation.width, 120);
        let open = LayoutRects::with_sidebar(area, &theme, true);
        assert!(open.has_right_rail());
        assert!(open.conversation.width < layout.conversation.width);
        assert_eq!(open.conversation.right(), open.right_rail.unwrap().x);
        assert_eq!(open.right_rail.unwrap().right(), 120);

        // Minimum: 80x24
        let area = Rect::new(0, 0, 80, 24);
        let layout = LayoutRects::new(area, &theme);
        assert_eq!(layout.mode, LayoutMode::Minimum);
        assert!(!layout.has_right_rail());
        assert!(!layout.sidebar_available);

        // Narrow: 90x40
        let area = Rect::new(0, 0, 90, 40);
        let layout = LayoutRects::new(area, &theme);
        assert_eq!(layout.mode, LayoutMode::Narrow);
        assert!(!layout.has_right_rail());

        // Short: 120x30
        let area = Rect::new(0, 0, 120, 30);
        let layout = LayoutRects::new(area, &theme);
        assert_eq!(layout.mode, LayoutMode::Short);
        assert!(!layout.has_right_rail());
        assert!(LayoutRects::with_sidebar(area, &theme, true).has_right_rail());
    }

    #[test]
    fn test_comfortable_layout_dimensions() {
        let theme = Theme::default_dark();
        let area = Rect::new(0, 0, 120, 40);
        let layout = LayoutRects::with_sidebar(area, &theme, true);

        assert_eq!(layout.header.height, 1);
        assert_eq!(layout.status_bar.height, 1);
        assert_eq!(layout.conversation.width, 90);
        assert_eq!(layout.right_rail.unwrap().width, 30);
    }

    #[test]
    fn composer_takes_its_rows_from_the_panes() {
        let theme = Theme::default_dark();
        let layout = LayoutRects::new(Rect::new(0, 0, 80, 24), &theme);
        assert_eq!(layout.composer_height(3), 3);
        // The panes keep at least 3 rows, plus a blank row above the composer.
        assert_eq!(layout.composer_height(40), 18);
        assert_eq!(layout.composer_area(3), Rect::new(0, 20, 80, 3));
        let conversation = LayoutRects::above_composer(layout.conversation, 3);
        assert_eq!(conversation.height, 18);
        assert_eq!(
            layout.composer_area(3).y - conversation.bottom(),
            1,
            "leave one blank row between the pane and composer"
        );
        let max_height = layout.composer_height(40);
        let conversation = LayoutRects::above_composer(layout.conversation, max_height);
        assert_eq!(conversation.height, 3);
    }

    #[test]
    fn test_minimum_layout_dimensions() {
        let theme = Theme::default_dark();
        let area = Rect::new(0, 0, 80, 24);
        let layout = LayoutRects::new(area, &theme);

        assert_eq!(layout.header.height, 1);
        assert_eq!(layout.status_bar.height, 1);
        assert_eq!(layout.conversation.height, 22); // 24 - 1 - 1
        assert!(!layout.has_right_rail());
    }

    #[test]
    fn test_modal_centered() {
        let theme = Theme::default_dark();
        let area = Rect::new(0, 0, 80, 24);
        let layout = LayoutRects::new(area, &theme);

        // Modal should be centered (80% width, 50% height)
        assert_eq!(layout.modal.width, 64); // 80% of 80
        assert_eq!(layout.modal.height, 12); // 50% of 24
        assert_eq!(layout.modal.x, 8); // (80-64)/2
        assert_eq!(layout.modal.y, 6); // (24-12)/2
    }

    #[test]
    fn test_command_palette_position() {
        let theme = Theme::default_dark();
        let area = Rect::new(0, 0, 80, 24);
        let layout = LayoutRects::new(area, &theme);

        // Command palette at center-bottom, 80% width, 40% height
        assert_eq!(layout.command_palette.width, 64);
        assert_eq!(layout.command_palette.height, 10); // 40% of 24
    }

    #[test]
    fn test_hidden_right_rail_has_no_area() {
        let theme = Theme::default_dark();
        let area = Rect::new(0, 0, 80, 24);
        let layout = LayoutRects::new(area, &theme);

        let rail = layout.right_rail_area();
        assert_eq!(rail, Rect::default());
    }
}
