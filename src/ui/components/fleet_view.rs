//! FleetView panel — shows active sub-agents with status, tokens, depth, and controls.
//!
//! Per tui-design.md §5: right-rail panel for multi-agent delegation monitoring.

use super::{ListHits, WHEEL_LINES, move_selection, wrap_text};
use crate::events::{Event, SubAgentComplete, SubAgentError, SubAgentProgress};
use crate::ui::theme::{SemanticRole, Theme};
use ratatui::{
    buffer::Buffer,
    layout::Rect as RRect,
    prelude::Widget,
    text::{Line, Span},
    widgets::{List, ListItem, ListState, Paragraph},
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

/// Status of a sub-agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubAgentStatus {
    Starting,
    Running,
    Completed,
    Error,
    Cancelled,
}

/// Rendered state of a sub-agent for the FleetView.
#[derive(Debug, Clone)]
pub struct RenderedSubAgent {
    pub subagent_id: String,
    pub profile_name: String,
    pub status: SubAgentStatus,
    pub iteration: usize,
    pub message: String,
    pub report: String,
    pub tokens_used: u64,
    pub depth: u32,
    pub started_at: Instant,
    pub last_update: Instant,
    pub selected: bool,
}

/// FleetView panel for monitoring sub-agents.
#[derive(Debug)]
pub struct FleetView {
    agents: HashMap<String, RenderedSubAgent>,
    list_state: ListState,
    hits: ListHits,
    /// Ids of sub-agents whose full message is shown.
    detailed: HashSet<String>,
    theme: Arc<Theme>,
    reduced_motion: bool,
    spinner_frame: usize,
    last_tick: Instant,
}

impl FleetView {
    /// Create a new FleetView panel.
    pub fn new(theme: Arc<Theme>) -> Self {
        let reduced_motion = theme.reduced_motion.enabled;
        Self {
            agents: HashMap::new(),
            list_state: ListState::default(),
            hits: ListHits::default(),
            detailed: HashSet::new(),
            theme,
            reduced_motion,
            spinner_frame: 0,
            last_tick: Instant::now(),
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
        match event {
            Event::SubAgentProgress(progress) => {
                self.handle_progress(progress);
            }
            Event::SubAgentComplete(complete) => {
                self.handle_complete(complete);
            }
            Event::SubAgentError(error) => {
                self.handle_error(error);
            }
            Event::SubAgentEvent(child) => {
                if let Some(agent) = self.agents.get_mut(&child.subagent_id) {
                    match child.event.as_ref() {
                        Event::ToolCall(call) => {
                            agent.message = format!("Running {}", call.name);
                        }
                        Event::ModelCall(call) => {
                            agent.iteration = call.iteration;
                            if let Some(usage) = &call.usage {
                                agent.tokens_used += usage.total_tokens as u64;
                            }
                            agent.message = if call.retried {
                                format!("Retrying model call (attempt {})", call.attempt + 1)
                            } else {
                                "Analyzing".to_string()
                            };
                        }
                        _ => {}
                    }
                    agent.last_update = Instant::now();
                }
            }
            _ => {}
        }
    }

    /// Handle a progress event.
    fn handle_progress(&mut self, progress: &SubAgentProgress) {
        let now = Instant::now();
        let entry = self
            .agents
            .entry(progress.subagent_id.clone())
            .or_insert_with(|| RenderedSubAgent {
                subagent_id: progress.subagent_id.clone(),
                profile_name: "unknown".to_string(),
                status: SubAgentStatus::Starting,
                iteration: 0,
                message: String::new(),
                report: String::new(),
                tokens_used: 0,
                depth: 0,
                started_at: now,
                last_update: now,
                selected: false,
            });

        entry.iteration = progress.iteration;
        entry.message = progress.message.clone();
        entry.status = SubAgentStatus::Running;
        entry.last_update = now;
    }

    /// Handle a completion event.
    fn handle_complete(&mut self, complete: &SubAgentComplete) {
        if let Some(entry) = self.agents.get_mut(&complete.subagent_id) {
            entry.status = SubAgentStatus::Completed;
            entry.message = complete.summary.clone();
            entry.report = complete.result.output.clone();
            entry.tokens_used = complete.tokens_used;
            entry.last_update = Instant::now();
        }
    }

    /// Handle an error event.
    fn handle_error(&mut self, error: &SubAgentError) {
        if let Some(entry) = self.agents.get_mut(&error.subagent_id) {
            entry.status = SubAgentStatus::Error;
            entry.message = format!("{}: {}", error.code, error.message);
            entry.last_update = Instant::now();
        }
    }

    /// Add a sub-agent manually (when spawned).
    pub fn add_subagent(&mut self, subagent_id: String, profile_name: String, depth: u32) {
        let now = Instant::now();
        self.agents.insert(
            subagent_id.clone(),
            RenderedSubAgent {
                subagent_id: subagent_id.clone(),
                profile_name,
                status: SubAgentStatus::Starting,
                iteration: 0,
                message: "Starting...".to_string(),
                report: String::new(),
                tokens_used: 0,
                depth,
                started_at: now,
                last_update: now,
                selected: false,
            },
        );

        // Select the first agent if none selected
        if self.list_state.selected().is_none() && !self.agents.is_empty() {
            self.list_state.select(Some(0));
        }
    }

    /// Forget every sub-agent, for when the conversation is replaced.
    pub fn clear(&mut self) {
        self.agents.clear();
        self.detailed.clear();
        self.list_state.select(None);
    }

    /// Remove a completed sub-agent.
    pub fn remove_subagent(&mut self, subagent_id: &str) {
        self.agents.remove(subagent_id);
        // Adjust selection if needed
        if let Some(selected) = self.list_state.selected()
            && selected >= self.agents.len()
        {
            if self.agents.is_empty() {
                self.list_state.select(None);
            } else {
                self.list_state.select(Some(self.agents.len() - 1));
            }
        }
    }

    /// Sub-agents in a stable order (oldest first), matching the rendered list.
    fn ordered_agents(&self) -> Vec<&RenderedSubAgent> {
        let mut agents: Vec<_> = self.agents.values().collect();
        agents.sort_by(|a, b| {
            a.started_at
                .cmp(&b.started_at)
                .then_with(|| a.subagent_id.cmp(&b.subagent_id))
        });
        agents
    }

    /// Forget mouse regions (panel not drawn this frame).
    pub fn clear_hits(&mut self) {
        self.hits.clear();
    }

    /// Handle a mouse event. Wheel scrolls the list; a left click selects a sub-agent
    /// and shows/hides its full message. Returns true if the pointer was over this panel.
    pub fn handle_mouse(&mut self, mouse: crossterm::event::MouseEvent) -> bool {
        use crossterm::event::{MouseButton, MouseEventKind};
        if !self.hits.contains(mouse.column, mouse.row) {
            return false;
        }
        match mouse.kind {
            MouseEventKind::ScrollUp => {
                move_selection(&mut self.list_state, self.agents.len(), -WHEEL_LINES)
            }
            MouseEventKind::ScrollDown => {
                move_selection(&mut self.list_state, self.agents.len(), WHEEL_LINES)
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some((idx, _)) = self.hits.item_at(mouse.column, mouse.row)
                    && let Some(id) = self
                        .ordered_agents()
                        .get(idx)
                        .map(|a| a.subagent_id.clone())
                {
                    self.list_state.select(Some(idx));
                    if !self.detailed.remove(&id) {
                        self.detailed.insert(id);
                    }
                }
            }
            _ => {}
        }
        true
    }

    /// Get the currently selected sub-agent ID.
    pub fn selected_subagent(&self) -> Option<String> {
        let idx = self.list_state.selected()?;
        self.ordered_agents()
            .get(idx)
            .map(|a| a.subagent_id.clone())
    }

    /// Select next sub-agent.
    pub fn select_next(&mut self) {
        if self.agents.is_empty() {
            return;
        }
        let next = self
            .list_state
            .selected()
            .map_or(0, |i| (i + 1) % self.agents.len());
        self.list_state.select(Some(next));
    }

    /// Select previous sub-agent.
    pub fn select_prev(&mut self) {
        if self.agents.is_empty() {
            return;
        }
        let prev = self
            .list_state
            .selected()
            .map_or(0, |i| if i == 0 { self.agents.len() - 1 } else { i - 1 });
        self.list_state.select(Some(prev));
    }

    /// Get the abort sender for the selected sub-agent (if any).
    /// This would need to be connected from the TerminalApp.
    pub fn get_selected_abort(&self) -> Option<tokio::sync::oneshot::Sender<()>> {
        // This is a placeholder - actual abort senders are stored in TerminalApp
        None
    }

    /// Tick animation.
    pub fn tick(&mut self) {
        let now = Instant::now();
        if now.duration_since(self.last_tick).as_millis() >= 100 {
            self.spinner_frame = (self.spinner_frame + 1) % super::SPINNER.len();
            self.last_tick = now;
        }
    }

    /// Render the FleetView panel.
    pub fn render(&mut self, area: RRect, buf: &mut Buffer) {
        let inner = super::section(buf, area, "Agents", &self.theme);

        if self.agents.is_empty() {
            let msg = Paragraph::new("No active sub-agents")
                .style(self.theme.style(SemanticRole::CanvasMuted))
                .alignment(ratatui::layout::Alignment::Left);
            msg.render(inner, buf);
            return;
        }

        // Build list items - extract needed values first to avoid borrow issues
        let spinner_frame = self.spinner_frame;
        let theme = self.theme.clone();
        let agents: Vec<_> = self.ordered_agents().into_iter().cloned().collect();
        let wrap_width = inner.width.saturating_sub(6) as usize;
        let selected = self.list_state.selected();
        let items: Vec<ListItem> = agents
            .iter()
            .enumerate()
            .map(|(idx, agent)| {
                let detail = if self.detailed.contains(&agent.subagent_id) {
                    wrap_text(
                        if agent.report.is_empty() {
                            &agent.message
                        } else {
                            &agent.report
                        },
                        wrap_width,
                    )
                } else {
                    Vec::new()
                };
                let row = Self::render_agent_item_static(agent, spinner_frame, &theme, detail);
                Self::mark_row(row, inner.width as usize, selected == Some(idx), &theme)
            })
            .collect();
        let heights: Vec<usize> = items.iter().map(ListItem::height).collect();

        let list = List::new(items);
        ratatui::widgets::StatefulWidget::render(list, inner, buf, &mut self.list_state);
        self.hits.record(inner, self.list_state.offset(), heights);
    }

    /// Apply the shared selection style to an agent's first row and indent the rest.
    fn mark_row<'a>(
        lines: Vec<Line<'a>>,
        width: usize,
        selected: bool,
        theme: &Theme,
    ) -> ListItem<'a> {
        let rows: Vec<Line<'a>> = lines
            .into_iter()
            .enumerate()
            .map(|(i, line)| {
                if i == 0 {
                    super::overlay::selected_row(line.spans, width, selected, theme)
                } else {
                    let mut spans = vec![Span::raw(super::overlay::UNSELECTED)];
                    spans.extend(line.spans);
                    Line::from(spans)
                }
            })
            .collect();
        ListItem::new(rows)
    }

    /// Render a single agent item's rows (static to avoid borrow issues).
    fn render_agent_item_static<'a>(
        agent: &'a RenderedSubAgent,
        spinner_frame: usize,
        theme: &Arc<Theme>,
        detail: Vec<String>,
    ) -> Vec<Line<'a>> {
        let status_icon = match agent.status {
            SubAgentStatus::Starting => "⏳",
            SubAgentStatus::Running => super::SPINNER[spinner_frame % super::SPINNER.len()],
            SubAgentStatus::Completed => "✓",
            SubAgentStatus::Error => "✗",
            SubAgentStatus::Cancelled => "⊘",
        };

        let status_color = match agent.status {
            SubAgentStatus::Starting => theme.style(SemanticRole::Warn),
            SubAgentStatus::Running => theme.style(SemanticRole::Tool),
            SubAgentStatus::Completed => theme.style(SemanticRole::Ok),
            SubAgentStatus::Error => theme.style(SemanticRole::Error),
            SubAgentStatus::Cancelled => theme.style(SemanticRole::System),
        };

        let elapsed = agent.started_at.elapsed().as_secs();
        let elapsed_str = format!("{:02}:{:02}", elapsed / 60, elapsed % 60);

        let line = Line::from(vec![
            Span::styled(format!("{} ", status_icon), status_color),
            Span::styled(&agent.subagent_id, theme.style(SemanticRole::Tool)),
            Span::raw(" "),
            Span::styled(
                format!("({})", agent.profile_name),
                theme.style(SemanticRole::System),
            ),
            Span::raw(" "),
            Span::styled(
                format!("depth={}", agent.depth),
                theme.style(SemanticRole::CanvasMuted),
            ),
            Span::raw(" "),
            Span::styled(
                format!("iter={}", agent.iteration),
                theme.style(SemanticRole::CanvasMuted),
            ),
            Span::raw(" "),
            Span::styled(
                format!("{}tok", agent.tokens_used),
                theme.style(SemanticRole::Warn),
            ),
            Span::raw(" "),
            Span::styled(elapsed_str, theme.style(SemanticRole::CanvasMuted)),
            Span::raw(" "),
            Span::styled(&agent.message, theme.style(SemanticRole::CanvasFg)),
        ]);

        let mut lines = vec![line];
        lines.extend(detail.into_iter().map(|text| {
            Line::from(vec![
                Span::raw("    "),
                Span::styled(text, theme.style(SemanticRole::CanvasFg)),
            ])
        }));
        lines
    }

    /// Get the number of active sub-agents.
    pub fn len(&self) -> usize {
        self.agents.len()
    }

    /// Check if there are no active sub-agents.
    pub fn is_empty(&self) -> bool {
        self.agents.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::theme::Theme;

    #[test]
    fn test_fleet_view_new() {
        let theme = Theme::default_dark();
        let fleet = FleetView::new(theme);
        assert!(fleet.is_empty());
        assert_eq!(fleet.len(), 0);
    }

    #[test]
    fn test_fleet_view_add_subagent() {
        let theme = Theme::default_dark();
        let mut fleet = FleetView::new(theme);
        fleet.add_subagent("subagent-1".to_string(), "coder".to_string(), 1);
        assert_eq!(fleet.len(), 1);
        assert!(fleet.list_state.selected().is_some());
    }

    #[test]
    fn test_fleet_view_mouse_click_selects_and_shows_message() {
        use crate::ui::components::test_util::click;
        let mut fleet = FleetView::new(Theme::default_dark());
        fleet.add_subagent("subagent-1".to_string(), "coder".to_string(), 1);
        fleet.add_subagent("subagent-2".to_string(), "tester".to_string(), 1);
        let area = RRect::new(0, 0, 60, 10);
        fleet.render(area, &mut Buffer::empty(area));

        // Content starts at (1, 1); one row per collapsed agent.
        assert!(fleet.handle_mouse(click(5, 2)));
        assert_eq!(fleet.selected_subagent().as_deref(), Some("subagent-2"));
        assert!(fleet.detailed.contains("subagent-2"));
    }

    #[test]
    fn test_fleet_view_select_next_prev() {
        let theme = Theme::default_dark();
        let mut fleet = FleetView::new(theme);
        fleet.add_subagent("subagent-1".to_string(), "coder".to_string(), 1);
        fleet.add_subagent("subagent-2".to_string(), "tester".to_string(), 1);

        assert_eq!(fleet.list_state.selected(), Some(0));
        fleet.select_next();
        assert_eq!(fleet.list_state.selected(), Some(1));
        fleet.select_next();
        assert_eq!(fleet.list_state.selected(), Some(0));
        fleet.select_prev();
        assert_eq!(fleet.list_state.selected(), Some(1));
    }

    #[test]
    fn clear_forgets_every_subagent() {
        let mut fleet = FleetView::new(Theme::default_dark());
        fleet.add_subagent("subagent-1".to_string(), "coder".to_string(), 1);
        fleet.add_subagent("subagent-2".to_string(), "tester".to_string(), 1);
        assert_eq!(fleet.len(), 2);
        fleet.clear();
        assert!(fleet.is_empty());
        assert_eq!(fleet.list_state.selected(), None);
    }

    #[test]
    fn test_fleet_view_handle_progress() {
        let theme = Theme::default_dark();
        let mut fleet = FleetView::new(theme);
        fleet.add_subagent("subagent-1".to_string(), "coder".to_string(), 1);

        let progress = SubAgentProgress {
            subagent_id: "subagent-1".to_string(),
            iteration: 5,
            message: "Working on task...".to_string(),
            ts: 1234567890,
        };
        fleet.handle_event(&Event::SubAgentProgress(progress));

        let agent = fleet.agents.get("subagent-1").unwrap();
        assert_eq!(agent.iteration, 5);
        assert_eq!(agent.message, "Working on task...");
        assert_eq!(agent.status, SubAgentStatus::Running);
    }

    #[test]
    fn test_fleet_view_handle_complete() {
        let theme = Theme::default_dark();
        let mut fleet = FleetView::new(theme);
        fleet.add_subagent("subagent-1".to_string(), "coder".to_string(), 1);

        let complete = SubAgentComplete {
            subagent_id: "subagent-1".to_string(),
            todo_id: "todo-1".to_string(),
            summary: "Task completed successfully".to_string(),
            tokens_used: 1500,
            result: crate::events::ToolResult {
                id: "result-1".to_string(),
                name: "subagent".to_string(),
                args: serde_json::json!({}),
                output: "done".to_string(),
                ok: true,
                duration_ms: 1000,
                truncated: false,
                exit_code: Some(0),
                timed_out: false,
                cancelled: false,
                images: Vec::new(),
            },
            ts: 1234567890,
        };
        fleet.handle_event(&Event::SubAgentComplete(complete));

        let agent = fleet.agents.get("subagent-1").unwrap();
        assert_eq!(agent.status, SubAgentStatus::Completed);
        assert_eq!(agent.tokens_used, 1500);
        assert_eq!(agent.message, "Task completed successfully");
        assert_eq!(agent.report, "done");
        fleet.detailed.insert("subagent-1".into());
        for (width, height) in [(80, 24), (120, 40)] {
            let area = RRect::new(0, 0, width, height);
            let mut buffer = Buffer::empty(area);
            fleet.render(area, &mut buffer);
            let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
            assert!(text.contains("done"));
        }
    }

    #[test]
    fn scoped_activity_updates_only_its_child() {
        let mut fleet = FleetView::new(Theme::default_dark());
        for id in ["one", "two"] {
            fleet.add_subagent(id.into(), "explore".into(), 1);
        }
        fleet.handle_event(&Event::SubAgentEvent(crate::events::SubAgentEvent {
            subagent_id: "two".into(),
            event: Box::new(Event::ToolCall(crate::events::ToolCall {
                id: "read-1".into(),
                name: "read".into(),
                args: serde_json::json!({}),
                status: crate::events::ToolCallStatus::Pending,
            })),
        }));
        assert_eq!(fleet.agents["one"].message, "Starting...");
        assert_eq!(fleet.agents["two"].message, "Running read");
    }

    #[test]
    fn test_fleet_view_handle_error() {
        let theme = Theme::default_dark();
        let mut fleet = FleetView::new(theme);
        fleet.add_subagent("subagent-1".to_string(), "coder".to_string(), 1);

        let error = SubAgentError {
            subagent_id: "subagent-1".to_string(),
            code: "execution_failed".to_string(),
            message: "Something went wrong".to_string(),
            ts: 1234567890,
        };
        fleet.handle_event(&Event::SubAgentError(error));

        let agent = fleet.agents.get("subagent-1").unwrap();
        assert_eq!(agent.status, SubAgentStatus::Error);
        assert!(agent.message.contains("execution_failed"));
    }
}
