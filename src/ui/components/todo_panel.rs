//! Todo panel component — ordered list with checkboxes per tui-design.md §5.5.
//!
//! Each row shows checkbox glyph ([ ] / [x]), short title, status chip.
//! Add via `/todo`; completing toggles the row.
//! Completed items fade to `muted`.

use super::{ListHits, WHEEL_LINES, move_selection, wrap_text};
use crate::events::{Event, Todo};
use crate::ui::theme::{SemanticRole, Theme};
use ratatui::{
    buffer::Buffer,
    layout::{Alignment, Rect as RRect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Widget},
};
use std::collections::HashSet;
use std::sync::Arc;

/// Todo panel state.
#[derive(Debug)]
pub struct TodoPanel {
    todos: Vec<Todo>,
    list_state: ListState,
    hits: ListHits,
    /// Ids of todos whose full title is shown.
    detailed: HashSet<String>,
    theme: Arc<Theme>,
    reduced_motion: bool,
    expanded: bool,
}

impl TodoPanel {
    pub fn new(theme: Arc<Theme>) -> Self {
        let reduced_motion = theme.reduced_motion.enabled;
        Self {
            todos: Vec::new(),
            list_state: ListState::default(),
            hits: ListHits::default(),
            detailed: HashSet::new(),
            theme,
            reduced_motion,
            expanded: true,
        }
    }

    /// Forget mouse regions (panel not drawn this frame).
    pub fn clear_hits(&mut self) {
        self.hits.clear();
    }

    /// Handle a mouse event. Wheel scrolls the list; a left click selects a todo and
    /// shows/hides its full title; clicking the collapsed summary expands the panel.
    /// Returns true if the pointer was over this panel.
    pub fn handle_mouse(&mut self, mouse: crossterm::event::MouseEvent) -> bool {
        use crossterm::event::{MouseButton, MouseEventKind};
        if !self.hits.contains(mouse.column, mouse.row) {
            return false;
        }
        match mouse.kind {
            MouseEventKind::ScrollUp => {
                move_selection(&mut self.list_state, self.todos.len(), -WHEEL_LINES)
            }
            MouseEventKind::ScrollDown => {
                move_selection(&mut self.list_state, self.todos.len(), WHEEL_LINES)
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if !self.expanded {
                    self.expanded = true;
                } else if let Some((idx, _)) = self.hits.item_at(mouse.column, mouse.row)
                    && let Some(todo) = self.todos.get(idx)
                {
                    self.list_state.select(Some(idx));
                    if !self.detailed.remove(&todo.id) {
                        self.detailed.insert(todo.id.clone());
                    }
                }
            }
            _ => {}
        }
        true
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
        if let Event::Todo(todo) = event {
            self.update_todo(todo.clone())
        }
    }

    /// Update or add a todo.
    fn update_todo(&mut self, todo: Todo) {
        let was_empty = self.todos.is_empty();
        if let Some(existing) = self.todos.iter_mut().find(|t| t.id == todo.id) {
            *existing = todo;
        } else {
            self.todos.push(todo);
        }
        // Auto-select first item if list was empty
        if was_empty && !self.todos.is_empty() {
            self.list_state.select(Some(0));
        }
    }

    /// Toggle todo completion by index.
    pub fn toggle(&mut self, index: usize) {
        if let Some(todo) = self.todos.get_mut(index) {
            todo.done = !todo.done;
        }
    }

    /// Remove a todo by index.
    pub fn remove(&mut self, index: usize) {
        if index < self.todos.len() {
            self.todos.remove(index);
        }
    }

    /// Clear completed todos.
    pub fn clear_completed(&mut self) {
        self.todos.retain(|t| !t.done);
    }

    /// Set expanded/collapsed state.
    pub fn set_expanded(&mut self, expanded: bool) {
        self.expanded = expanded;
    }

    /// Toggle expanded state.
    pub fn toggle_expanded(&mut self) {
        self.expanded = !self.expanded;
    }

    /// Select next todo.
    pub fn select_next(&mut self) {
        let i = self.list_state.selected().unwrap_or(0);
        if i + 1 < self.todos.len() {
            self.list_state.select(Some(i + 1));
        }
    }

    /// Select previous todo.
    pub fn select_prev(&mut self) {
        let i = self.list_state.selected().unwrap_or(0);
        if i > 0 {
            self.list_state.select(Some(i - 1));
        }
    }

    /// Get selected todo index.
    pub fn selected(&self) -> Option<usize> {
        self.list_state.selected()
    }

    /// Render the todo panel.
    pub fn render(&mut self, area: RRect, buf: &mut Buffer) {
        if !self.expanded {
            self.render_collapsed(area, buf);
            return;
        }

        let block = Block::default()
            .title(" Todos ")
            .borders(Borders::ALL)
            .border_style(self.theme.style(SemanticRole::CanvasBorder))
            .style(self.theme.style(SemanticRole::CanvasBg));

        let inner = RRect {
            x: area.x + 1,
            y: area.y + 1,
            width: area.width.saturating_sub(2),
            height: area.height.saturating_sub(2),
        };
        let content = block.inner(inner);
        // Leave room for the highlight symbol and indent when wrapping full titles.
        let wrap_width = content.width.saturating_sub(6) as usize;

        let items: Vec<ListItem> = self
            .todos
            .iter()
            .enumerate()
            .map(|(idx, todo)| self.render_todo(idx, todo, wrap_width))
            .collect();
        let heights: Vec<usize> = items.iter().map(ListItem::height).collect();

        let list = List::new(items)
            .block(block)
            .highlight_style(
                Style::default()
                    .bg(self.theme.color(SemanticRole::CanvasBorder))
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("► ");

        let mut state = self.list_state.clone();
        ratatui::widgets::StatefulWidget::render(list, inner, buf, &mut state);
        self.hits.record(content, state.offset(), heights);
        self.list_state = state;
    }

    /// Render collapsed state (just a summary line).
    fn render_collapsed(&mut self, area: RRect, buf: &mut Buffer) {
        self.hits.set_area(area);
        let total = self.todos.len();
        let done = self.todos.iter().filter(|t| t.done).count();
        let pending = total - done;

        let line = Line::from(vec![
            Span::styled(
                " Todos ",
                self.theme
                    .style(SemanticRole::Tool)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(": "),
            Span::styled(done.to_string(), self.theme.style(SemanticRole::Ok)),
            Span::raw("/"),
            Span::styled(total.to_string(), self.theme.style(SemanticRole::CanvasFg)),
            Span::raw(" done, "),
            Span::styled(pending.to_string(), self.theme.style(SemanticRole::Pending)),
            Span::raw(" pending"),
            Span::raw("  [Enter to expand]"),
        ]);

        Paragraph::new(line)
            .style(self.theme.style(SemanticRole::CanvasBg))
            .alignment(Alignment::Left)
            .render(area, buf);
    }

    /// Render a single todo item.
    fn render_todo(&self, _idx: usize, todo: &Todo, wrap_width: usize) -> ListItem<'_> {
        let checkbox = if todo.done { "[x]" } else { "[ ]" };
        let checkbox_style = if todo.done {
            self.theme.style(SemanticRole::Ok)
        } else {
            self.theme.style(SemanticRole::Pending)
        };

        let title_style = if todo.done {
            self.theme
                .style(SemanticRole::CanvasMuted)
                .add_modifier(Modifier::CROSSED_OUT)
        } else {
            self.theme.style(SemanticRole::CanvasFg)
        };

        let status_chip = if todo.done {
            Span::styled(" done ", self.chip_style(SemanticRole::Ok))
        } else {
            Span::styled(" pending ", self.chip_style(SemanticRole::Pending))
        };

        let mut lines = vec![Line::from(vec![
            Span::styled(checkbox, checkbox_style.add_modifier(Modifier::BOLD)),
            Span::raw(" "),
            Span::styled(todo.title.clone(), title_style),
            Span::raw(" "),
            status_chip,
        ])];

        if self.detailed.contains(&todo.id) {
            for text in wrap_text(&todo.title, wrap_width) {
                lines.push(Line::from(vec![
                    Span::raw("    "),
                    Span::styled(text, self.theme.style(SemanticRole::CanvasFg)),
                ]));
            }
        }

        ListItem::new(lines).style(self.theme.style(SemanticRole::CanvasBg))
    }

    /// Get chip style for a semantic role.
    fn chip_style(&self, role: SemanticRole) -> Style {
        let (fg, bg) = match role {
            SemanticRole::Ok => (SemanticRole::CanvasBg, SemanticRole::Ok),
            SemanticRole::Pending => (SemanticRole::CanvasBg, SemanticRole::Pending),
            _ => (SemanticRole::CanvasFg, SemanticRole::CanvasBg),
        };
        Style::default()
            .fg(self.theme.color(fg))
            .bg(self.theme.color(bg))
            .add_modifier(Modifier::BOLD)
    }

    /// Get todo count.
    pub fn len(&self) -> usize {
        self.todos.len()
    }

    /// Check if empty.
    pub fn is_empty(&self) -> bool {
        self.todos.is_empty()
    }

    /// Get completed count.
    pub fn completed_count(&self) -> usize {
        self.todos.iter().filter(|t| t.done).count()
    }

    /// Get pending count.
    pub fn pending_count(&self) -> usize {
        self.todos.iter().filter(|t| !t.done).count()
    }
}

impl Default for TodoPanel {
    fn default() -> Self {
        Self::new(Theme::default_dark())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::Todo;
    use std::sync::Arc;

    fn test_theme() -> Arc<Theme> {
        Theme::default_dark()
    }

    #[test]
    fn test_todo_panel_new() {
        let panel = TodoPanel::new(test_theme());
        assert!(panel.is_empty());
        assert_eq!(panel.len(), 0);
    }

    #[test]
    fn test_add_todo() {
        let mut panel = TodoPanel::new(test_theme());
        let todo = Todo {
            id: "1".to_string(),
            title: "Test task".to_string(),
            done: false,
        };
        panel.handle_event(&crate::events::Event::Todo(todo));
        assert_eq!(panel.len(), 1);
        assert_eq!(panel.pending_count(), 1);
    }

    fn rendered_panel(titles: &[&str]) -> TodoPanel {
        let mut panel = TodoPanel::new(test_theme());
        for (i, title) in titles.iter().enumerate() {
            panel.handle_event(&crate::events::Event::Todo(Todo {
                id: i.to_string(),
                title: title.to_string(),
                done: false,
            }));
        }
        let area = RRect::new(0, 0, 40, 12);
        panel.render(area, &mut Buffer::empty(area));
        panel
    }

    #[test]
    fn test_mouse_click_shows_full_title_and_moves_following_rows() {
        use crate::ui::components::test_util::click;
        let mut panel = rendered_panel(&["first task", "second task"]);

        // Content starts at (2, 2).
        assert!(panel.handle_mouse(click(5, 2)));
        assert!(panel.detailed.contains("0"));
        assert_eq!(panel.selected(), Some(0));

        // After re-rendering, item 0 spans two or more rows, so row 3 is still item 0.
        let area = RRect::new(0, 0, 40, 12);
        panel.render(area, &mut Buffer::empty(area));
        panel.handle_mouse(click(5, 3));
        assert!(!panel.detailed.contains("0"));
        assert!(!panel.detailed.contains("1"));

        // Clicking again hides it; the second item is now on row 3.
        panel.render(area, &mut Buffer::empty(area));
        panel.handle_mouse(click(5, 3));
        assert!(panel.detailed.contains("1"));
    }

    #[test]
    fn test_mouse_click_on_collapsed_summary_expands() {
        use crate::ui::components::test_util::click;
        let mut panel = rendered_panel(&["task"]);
        panel.set_expanded(false);
        let area = RRect::new(0, 0, 40, 12);
        panel.render(area, &mut Buffer::empty(area));

        assert!(panel.handle_mouse(click(3, 1)));
        assert!(panel.expanded);
    }

    #[test]
    fn test_toggle_todo() {
        let mut panel = TodoPanel::new(test_theme());
        let todo = Todo {
            id: "1".to_string(),
            title: "Test task".to_string(),
            done: false,
        };
        panel.handle_event(&crate::events::Event::Todo(todo));
        panel.toggle(0);
        assert!(panel.todos[0].done);
        assert_eq!(panel.completed_count(), 1);
    }

    #[test]
    fn test_update_existing_todo() {
        let mut panel = TodoPanel::new(test_theme());
        let todo1 = Todo {
            id: "1".to_string(),
            title: "Test task".to_string(),
            done: false,
        };
        panel.handle_event(&crate::events::Event::Todo(todo1));

        let todo2 = Todo {
            id: "1".to_string(),
            title: "Updated task".to_string(),
            done: true,
        };
        panel.handle_event(&crate::events::Event::Todo(todo2));

        assert_eq!(panel.len(), 1);
        assert_eq!(panel.todos[0].title, "Updated task");
        assert!(panel.todos[0].done);
    }

    #[test]
    fn test_remove_todo() {
        let mut panel = TodoPanel::new(test_theme());
        let todo = Todo {
            id: "1".to_string(),
            title: "Test task".to_string(),
            done: false,
        };
        panel.handle_event(&crate::events::Event::Todo(todo));
        panel.remove(0);
        assert!(panel.is_empty());
    }

    #[test]
    fn test_clear_completed() {
        let mut panel = TodoPanel::new(test_theme());
        let todo1 = Todo {
            id: "1".to_string(),
            title: "Task 1".to_string(),
            done: true,
        };
        let todo2 = Todo {
            id: "2".to_string(),
            title: "Task 2".to_string(),
            done: false,
        };
        panel.handle_event(&crate::events::Event::Todo(todo1));
        panel.handle_event(&crate::events::Event::Todo(todo2));
        panel.clear_completed();
        assert_eq!(panel.len(), 1);
        assert_eq!(panel.todos[0].id, "2");
    }

    #[test]
    fn test_expand_collapse() {
        let mut panel = TodoPanel::new(test_theme());
        assert!(panel.expanded);
        panel.toggle_expanded();
        assert!(!panel.expanded);
        panel.toggle_expanded();
        assert!(panel.expanded);
    }

    #[test]
    fn test_selection() {
        let mut panel = TodoPanel::new(test_theme());
        for i in 0..3 {
            panel.handle_event(&crate::events::Event::Todo(Todo {
                id: i.to_string(),
                title: format!("Task {}", i),
                done: false,
            }));
        }
        assert_eq!(panel.selected(), Some(0));
        panel.select_next();
        assert_eq!(panel.selected(), Some(1));
        panel.select_next();
        assert_eq!(panel.selected(), Some(2));
        panel.select_next(); // Should stay at 2
        assert_eq!(panel.selected(), Some(2));
        panel.select_prev();
        assert_eq!(panel.selected(), Some(1));
    }
}
