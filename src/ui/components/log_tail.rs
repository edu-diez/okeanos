//! Log tail panel component — newest JSONL line at bottom per tui-design.md §5.8.
//!
//! Autoscroll on new lines; level color (system/ok/error); optional filter chips.

use super::{ListHits, WHEEL_LINES, wrap_line};
use crate::events::{Event, Log, LogLevel};
use crate::ui::theme::{SemanticRole, Theme};
use ratatui::{
    buffer::Buffer,
    layout::Rect as RRect,
    style::Style,
    text::{Line, Span},
    widgets::{List, ListItem, ListState, Scrollbar, ScrollbarOrientation},
};
use std::collections::VecDeque;
use std::sync::Arc;

/// Maximum log lines to keep.
const MAX_LOG_LINES: usize = 500;

/// Log tail panel state.
#[derive(Debug)]
pub struct LogTailPanel {
    logs: VecDeque<LogEntry>,
    list_state: ListState,
    hits: ListHits,
    auto_scroll: bool,
    theme: Arc<Theme>,
    reduced_motion: bool,
    filter: LogFilter,
}

#[derive(Debug, Clone)]
struct LogEntry {
    log: Log,
    /// Local time the entry was logged, formatted once so it never changes.
    time: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LogFilter {
    #[default]
    All,
    ErrorsOnly,
    WarningsAndErrors,
    SystemOnly,
}

impl LogTailPanel {
    pub fn new(theme: Arc<Theme>) -> Self {
        let reduced_motion = theme.reduced_motion.enabled;
        Self {
            logs: VecDeque::with_capacity(MAX_LOG_LINES),
            list_state: ListState::default(),
            hits: ListHits::default(),
            auto_scroll: true,
            theme,
            reduced_motion,
            filter: LogFilter::All,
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

    /// Handle an event from the event stream.
    pub fn handle_event(&mut self, event: &Event) {
        if let Event::Log(log) = event {
            self.add_log(log.clone());
        }
    }

    /// Add a log entry.
    fn add_log(&mut self, log: Log) {
        let time = jiff::ZonedDateTime::now().strftime("%H:%M:%S").to_string();
        self.add_log_at(log, time);
    }

    /// Add a log entry stamped with `time` (`HH:MM:SS`).
    pub(crate) fn add_log_at(&mut self, log: Log, time: String) {
        let entry = LogEntry { log, time };

        self.logs.push_back(entry);
        if self.logs.len() > MAX_LOG_LINES {
            self.logs.pop_front();
        }

        if self.auto_scroll {
            self.scroll_to_bottom();
        }
    }

    /// Set the log filter.
    pub fn set_filter(&mut self, filter: LogFilter) {
        self.filter = filter;
    }

    /// Cycle to next filter.
    pub fn cycle_filter(&mut self) {
        self.filter = match self.filter {
            LogFilter::All => LogFilter::ErrorsOnly,
            LogFilter::ErrorsOnly => LogFilter::WarningsAndErrors,
            LogFilter::WarningsAndErrors => LogFilter::SystemOnly,
            LogFilter::SystemOnly => LogFilter::All,
        };
    }

    /// Get current filter.
    pub fn filter(&self) -> LogFilter {
        self.filter
    }

    /// Scroll up.
    pub fn scroll_up(&mut self) {
        self.auto_scroll = false;
        let i = self
            .list_state
            .selected()
            .unwrap_or(self.filtered_count().saturating_sub(1));
        if i > 0 {
            self.list_state.select(Some(i - 1));
        }
    }

    /// Scroll down.
    pub fn scroll_down(&mut self) {
        let i = self.list_state.selected().unwrap_or(0);
        let max = self.filtered_count().saturating_sub(1);
        if i < max {
            self.list_state.select(Some(i + 1));
        } else {
            self.scroll_to_bottom();
        }
    }

    /// Scroll to bottom.
    pub fn scroll_to_bottom(&mut self) {
        self.auto_scroll = true;
        let count = self.filtered_count();
        if count > 0 {
            self.list_state.select(Some(count - 1));
        }
    }

    /// Forget mouse regions (panel not drawn this frame).
    pub fn clear_hits(&mut self) {
        self.hits.clear();
    }

    /// Handle a mouse event. Wheel scrolls (reaching the bottom resumes autoscroll); a
    /// left click selects a line.
    /// Returns true if the pointer was over this panel.
    pub fn handle_mouse(&mut self, mouse: crossterm::event::MouseEvent) -> bool {
        use crossterm::event::{MouseButton, MouseEventKind};
        if !self.hits.contains(mouse.column, mouse.row) {
            return false;
        }
        match mouse.kind {
            MouseEventKind::ScrollUp => {
                for _ in 0..WHEEL_LINES {
                    self.scroll_up();
                }
            }
            MouseEventKind::ScrollDown => {
                for _ in 0..WHEEL_LINES {
                    self.scroll_down();
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some((idx, _)) = self.hits.item_at(mouse.column, mouse.row) {
                    self.auto_scroll = false;
                    self.list_state.select(Some(idx));
                }
            }
            _ => {}
        }
        true
    }

    /// Get filtered log count.
    fn filtered_count(&self) -> usize {
        self.logs
            .iter()
            .filter(|e| self.matches_filter(&e.log))
            .count()
    }

    /// Check if log entry matches current filter.
    fn matches_filter(&self, log: &Log) -> bool {
        match self.filter {
            LogFilter::All => true,
            LogFilter::ErrorsOnly => log.level == LogLevel::Error,
            LogFilter::WarningsAndErrors => matches!(log.level, LogLevel::Warn | LogLevel::Error),
            LogFilter::SystemOnly => log.level == LogLevel::Info || log.level == LogLevel::Debug,
        }
    }

    /// Get filtered logs.
    fn filtered_logs(&self) -> Vec<&LogEntry> {
        self.logs
            .iter()
            .filter(|e| self.matches_filter(&e.log))
            .collect()
    }

    /// Render the log tail panel.
    pub fn render(&mut self, area: RRect, buf: &mut Buffer) {
        let content = super::section(buf, area, &self.title(), &self.theme);
        let width = content.width as usize;

        let selected = self.list_state.selected();
        let items: Vec<ListItem> = self
            .filtered_logs()
            .iter()
            .enumerate()
            .map(|(idx, entry)| self.render_log_entry(entry, width, selected == Some(idx)))
            .collect();
        let heights: Vec<usize> = items.iter().map(ListItem::height).collect();

        let list = List::new(items);
        let mut state = self.list_state;
        ratatui::widgets::StatefulWidget::render(list, content, buf, &mut state);
        self.hits.record(content, state.offset(), heights);
        self.list_state = state;

        // Scrollbar in the column right of the content.
        if self.filtered_count() > content.height as usize && content.width > 0 {
            let track = RRect::new(content.right(), content.y, 1, content.height);
            let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(None)
                .end_symbol(None)
                .track_symbol(Some("│"))
                .track_style(self.theme.style(SemanticRole::Faint))
                .thumb_symbol("▐")
                .thumb_style(self.theme.style(SemanticRole::CanvasMuted));
            let mut scrollbar_state = ratatui::widgets::ScrollbarState::new(self.filtered_count())
                .position(self.list_state.selected().unwrap_or(0));
            ratatui::widgets::StatefulWidget::render(scrollbar, track, buf, &mut scrollbar_state);
        }
    }

    /// Get panel title with filter indicator.
    fn title(&self) -> String {
        let filter_str = match self.filter {
            LogFilter::All => "All",
            LogFilter::ErrorsOnly => "Errors",
            LogFilter::WarningsAndErrors => "Warn+Err",
            LogFilter::SystemOnly => "System",
        };
        format!("Logs [{}]", filter_str)
    }

    /// Render a single log entry in rows of `width`, after the selection marker column.
    fn render_log_entry(&self, entry: &LogEntry, width: usize, selected: bool) -> ListItem<'_> {
        let log = &entry.log;
        let wrap_width = width.saturating_sub(2);

        let (level_glyph, level_role) = match log.level {
            LogLevel::Trace => ("·", SemanticRole::CanvasMuted),
            LogLevel::Debug => ("·", SemanticRole::CanvasMuted),
            LogLevel::Info => ("ℹ", SemanticRole::System),
            LogLevel::Warn => ("⚠", SemanticRole::Warn),
            LogLevel::Error => ("✗", SemanticRole::Error),
        };

        let ts = entry.time.clone();

        let line = Line::from(vec![
            Span::styled(level_glyph, self.theme.style(level_role)),
            Span::raw(" "),
            Span::styled(ts, self.theme.style(SemanticRole::CanvasMuted)),
            Span::raw(" "),
            Span::styled(log.message.clone(), self.log_level_style(log.level.clone())),
        ]);

        // Long messages wrap under the message text, after the glyph and time.
        let prefix = 1 + 1 + entry.time.chars().count() + 1;
        let rows = wrap_line(line, wrap_width, 4, prefix)
            .into_iter()
            .enumerate()
            .map(|(i, row)| {
                let row = super::overlay::selected_row(row.spans, width, selected, &self.theme);
                if i == 0 || !selected {
                    return row;
                }
                // Continuation rows keep the selection background without the marker.
                let mut row = row;
                row.spans[0] = Span::raw(super::overlay::UNSELECTED);
                row
            })
            .collect::<Vec<_>>();
        ListItem::new(rows)
    }

    /// Get style for log level.
    fn log_level_style(&self, level: LogLevel) -> Style {
        match level {
            LogLevel::Trace | LogLevel::Debug => self.theme.style(SemanticRole::CanvasMuted),
            LogLevel::Info => self.theme.style(SemanticRole::System),
            LogLevel::Warn => self.theme.style(SemanticRole::Warn),
            LogLevel::Error => self.theme.style(SemanticRole::Error),
        }
    }

    /// Get log count.
    pub fn len(&self) -> usize {
        self.logs.len()
    }

    /// Check if empty.
    pub fn is_empty(&self) -> bool {
        self.logs.is_empty()
    }
}

impl Default for LogTailPanel {
    fn default() -> Self {
        Self::new(Theme::default_dark())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{Log, LogLevel};
    use std::sync::Arc;

    fn test_theme() -> Arc<Theme> {
        Theme::default_dark()
    }

    #[test]
    fn test_log_tail_new() {
        let panel = LogTailPanel::new(test_theme());
        assert!(panel.is_empty());
        assert_eq!(panel.len(), 0);
    }

    #[test]
    fn test_add_log() {
        let mut panel = LogTailPanel::new(test_theme());
        let log = Log {
            level: LogLevel::Info,
            message: "Test message".to_string(),
        };
        panel.handle_event(&crate::events::Event::Log(log));
        assert_eq!(panel.len(), 1);
    }

    fn rendered_panel(n: usize) -> LogTailPanel {
        let mut panel = LogTailPanel::new(test_theme());
        for i in 0..n {
            panel.handle_event(&crate::events::Event::Log(Log {
                level: LogLevel::Info,
                message: format!("message {i}"),
            }));
        }
        let area = RRect::new(0, 0, 50, 10);
        panel.render(area, &mut Buffer::empty(area));
        panel
    }

    #[test]
    fn test_mouse_wheel_scrolls_and_bottom_resumes_autoscroll() {
        use crate::ui::components::test_util::mouse;
        use crossterm::event::MouseEventKind;
        let mut panel = rendered_panel(30);
        assert_eq!(panel.list_state.selected(), Some(29));

        panel.handle_mouse(mouse(MouseEventKind::ScrollUp, 5, 4));
        assert_eq!(panel.list_state.selected(), Some(26));
        assert!(!panel.auto_scroll);

        panel.handle_mouse(mouse(MouseEventKind::ScrollDown, 5, 4));
        panel.handle_mouse(mouse(MouseEventKind::ScrollDown, 5, 4));
        assert!(panel.auto_scroll);
        assert_eq!(panel.list_state.selected(), Some(29));
    }

    #[test]
    fn test_mouse_click_selects_a_line() {
        use crate::ui::components::test_util::click;
        let mut panel = rendered_panel(3);
        // Content starts at (1, 1); the first entry is on row 1.
        panel.handle_mouse(click(6, 1));
        assert_eq!(panel.list_state.selected(), Some(0));
        assert!(!panel.auto_scroll);
    }

    #[test]
    fn test_long_messages_wrap_instead_of_being_cut_off() {
        let mut panel = LogTailPanel::new(test_theme());
        panel.handle_event(&crate::events::Event::Log(Log {
            level: LogLevel::Info,
            message: "alpha beta gamma delta epsilon zeta eta theta iota kappa omega".to_string(),
        }));
        let area = RRect::new(0, 0, 40, 8);
        let mut buf = Buffer::empty(area);
        panel.render(area, &mut buf);
        let text: String = (0..area.height)
            .flat_map(|y| (0..area.width).map(move |x| (x, y)))
            .map(|(x, y)| buf[(x, y)].symbol().to_string())
            .collect();
        assert!(text.contains("omega"), "the end of the message is cut off");
    }

    #[test]
    fn test_log_levels() {
        let mut panel = LogTailPanel::new(test_theme());

        panel.handle_event(&crate::events::Event::Log(Log {
            level: LogLevel::Info,
            message: "Info".to_string(),
        }));
        panel.handle_event(&crate::events::Event::Log(Log {
            level: LogLevel::Warn,
            message: "Warn".to_string(),
        }));
        panel.handle_event(&crate::events::Event::Log(Log {
            level: LogLevel::Error,
            message: "Error".to_string(),
        }));
        panel.handle_event(&crate::events::Event::Log(Log {
            level: LogLevel::Debug,
            message: "Debug".to_string(),
        }));

        assert_eq!(panel.len(), 4);

        // Test filters
        panel.set_filter(LogFilter::All);
        assert_eq!(panel.filtered_count(), 4);

        panel.set_filter(LogFilter::ErrorsOnly);
        assert_eq!(panel.filtered_count(), 1);

        panel.set_filter(LogFilter::WarningsAndErrors);
        assert_eq!(panel.filtered_count(), 2);

        panel.set_filter(LogFilter::SystemOnly);
        assert_eq!(panel.filtered_count(), 2); // Info + Debug
    }

    #[test]
    fn test_cycle_filter() {
        let mut panel = LogTailPanel::new(test_theme());
        assert_eq!(panel.filter(), LogFilter::All);
        panel.cycle_filter();
        assert_eq!(panel.filter(), LogFilter::ErrorsOnly);
        panel.cycle_filter();
        assert_eq!(panel.filter(), LogFilter::WarningsAndErrors);
        panel.cycle_filter();
        assert_eq!(panel.filter(), LogFilter::SystemOnly);
        panel.cycle_filter();
        assert_eq!(panel.filter(), LogFilter::All);
    }

    #[test]
    fn test_auto_scroll() {
        let mut panel = LogTailPanel::new(test_theme());
        for i in 0..10 {
            panel.handle_event(&crate::events::Event::Log(Log {
                level: LogLevel::Info,
                message: format!("Msg {}", i),
            }));
        }
        panel.scroll_to_bottom();
        assert!(panel.auto_scroll);
        assert_eq!(panel.list_state.selected(), Some(9));

        panel.scroll_up();
        assert!(!panel.auto_scroll);
    }

    #[test]
    fn test_max_log_lines() {
        let mut panel = LogTailPanel::new(test_theme());
        for i in 0..600 {
            panel.handle_event(&crate::events::Event::Log(Log {
                level: LogLevel::Info,
                message: format!("Msg {}", i),
            }));
        }
        // Should be capped at MAX_LOG_LINES
        assert_eq!(panel.len(), MAX_LOG_LINES);
    }
}
