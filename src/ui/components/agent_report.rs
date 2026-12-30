//! Read-only agent reports, separate from the parent conversation.

use super::fleet_view::{FleetView, RenderedSubAgent, SubAgentStatus};
use super::overlay::{self, Tone};
use super::{WHEEL_LINES, rect_contains, wrap_line};
use crate::events::Event;
use crate::ui::theme::{SemanticRole, Theme};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    text::{Line, Span},
    widgets::{Paragraph, Widget},
};
use std::sync::Arc;

pub struct AgentReportViewer {
    theme: Arc<Theme>,
    agent: Option<RenderedSubAgent>,
    scroll: usize,
    scroll_limit: usize,
    page_rows: usize,
    panel: Rect,
    lines: Vec<Line<'static>>,
    cached_width: Option<u16>,
    #[cfg(feature = "markdown")]
    render_mode: super::RenderMode,
}

impl AgentReportViewer {
    pub fn new(theme: Arc<Theme>) -> Self {
        Self {
            theme,
            agent: None,
            scroll: 0,
            scroll_limit: 0,
            page_rows: 1,
            panel: Rect::default(),
            lines: Vec::new(),
            cached_width: None,
            #[cfg(feature = "markdown")]
            render_mode: super::RenderMode::Auto,
        }
    }

    pub fn set_theme(&mut self, theme: Arc<Theme>) {
        self.theme = theme;
        self.cached_width = None;
    }

    #[cfg(feature = "markdown")]
    pub fn set_render_mode(&mut self, mode: super::RenderMode) {
        self.render_mode = mode;
        self.cached_width = None;
    }

    pub fn is_visible(&self) -> bool {
        self.agent.is_some()
    }

    pub fn show(&mut self, agent: RenderedSubAgent) {
        self.agent = Some(agent);
        self.scroll = 0;
        self.scroll_limit = 0;
        self.panel = Rect::default();
        self.lines.clear();
        self.cached_width = None;
    }

    pub fn hide(&mut self) {
        self.agent = None;
        self.panel = Rect::default();
        self.lines.clear();
        self.cached_width = None;
    }

    pub fn handle_event(&mut self, event: &Event, fleet: &FleetView) {
        let id = match event {
            Event::SubAgentProgress(child) => &child.subagent_id,
            Event::SubAgentComplete(child) => &child.subagent_id,
            Event::SubAgentError(child) => &child.subagent_id,
            Event::SubAgentEvent(child) => &child.subagent_id,
            _ => return,
        };
        if let Some(previous) = self.agent.as_ref()
            && &previous.subagent_id == id
            && let Some(agent) = fleet.agent(id)
        {
            if previous.report != agent.report {
                self.scroll = 0;
            }
            if previous.report != agent.report
                || previous.message != agent.message
                || previous.status != agent.status
                || previous.profile_name != agent.profile_name
                || previous.depth != agent.depth
                || previous.tokens_used != agent.tokens_used
            {
                self.agent = Some(agent.clone());
                self.cached_width = None;
            }
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => self.hide(),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => self.hide(),
            KeyCode::Up => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::Down => self.scroll = self.scroll.saturating_add(1).min(self.scroll_limit),
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(self.page_rows),
            KeyCode::PageDown => {
                self.scroll = self
                    .scroll
                    .saturating_add(self.page_rows)
                    .min(self.scroll_limit);
            }
            KeyCode::Home => self.scroll = 0,
            KeyCode::End => self.scroll = self.scroll_limit,
            _ => {}
        }
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) {
        if !rect_contains(self.panel, mouse.column, mouse.row) {
            if matches!(mouse.kind, MouseEventKind::Down(_)) {
                self.hide();
            }
            return;
        }
        match mouse.kind {
            MouseEventKind::ScrollUp => {
                self.scroll = self.scroll.saturating_sub(WHEEL_LINES as usize);
            }
            MouseEventKind::ScrollDown => {
                self.scroll = self
                    .scroll
                    .saturating_add(WHEEL_LINES as usize)
                    .min(self.scroll_limit);
            }
            _ => {}
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) {
        let Some(agent) = &self.agent else {
            return;
        };
        let panel = overlay::centered(area, 90, 40, 160, area.height.saturating_sub(2));
        self.panel = panel;
        let inner =
            overlay::modal_frame(buf, panel, "Agent report", None, Tone::Normal, &self.theme);
        if inner.is_empty() {
            return;
        }
        if self.cached_width != Some(inner.width) {
            self.lines = self.render_lines(agent, inner.width);
            self.cached_width = Some(inner.width);
        }
        self.page_rows = (inner.height as usize).saturating_sub(1).max(1);
        self.scroll_limit = self.lines.len().saturating_sub(inner.height as usize);
        self.scroll = self.scroll.min(self.scroll_limit);
        let hint = format!(
            "{}-{}/{} · ↑/↓ · PgUp/PgDn · Tab agents · Esc close",
            self.scroll + 1,
            (self.scroll + inner.height as usize).min(self.lines.len()),
            self.lines.len(),
        );
        overlay::modal_frame(
            buf,
            panel,
            "Agent report",
            Some(&hint),
            Tone::Normal,
            &self.theme,
        );
        let visible: Vec<_> = self
            .lines
            .iter()
            .skip(self.scroll)
            .take(inner.height as usize)
            .cloned()
            .collect();
        Paragraph::new(visible).render(inner, buf);
    }

    fn render_lines(&self, agent: &RenderedSubAgent, width: u16) -> Vec<Line<'static>> {
        let status = match agent.status {
            SubAgentStatus::Starting => "starting",
            SubAgentStatus::Running => "running",
            SubAgentStatus::Completed => "completed",
            SubAgentStatus::Error => "failed",
            SubAgentStatus::Cancelled => "cancelled",
        };
        let metadata = format!(
            "{}\n{} · {status} · depth {} · {} tokens",
            agent.subagent_id, agent.profile_name, agent.depth, agent.tokens_used,
        );
        let mut lines = text_lines(&metadata, width, &self.theme, SemanticRole::CanvasMuted);
        lines.push(Line::default());
        let text = display_text(if agent.report.is_empty() {
            &agent.message
        } else {
            &agent.report
        });
        #[cfg(feature = "markdown")]
        let body = super::markdown::render_markdown(&text, &self.theme, width, self.render_mode);
        #[cfg(not(feature = "markdown"))]
        let body = text_lines(&text, width, &self.theme, SemanticRole::CanvasFg);
        for line in body {
            lines.extend(wrap_line(line, width as usize, 0, 0));
        }
        lines
    }
}

fn display_text(text: &str) -> String {
    text.replace("\r\n", "\n")
        .chars()
        .map(|c| {
            if c.is_control() && c != '\n' && c != '\t' {
                '·'
            } else {
                c
            }
        })
        .collect::<String>()
        .replace('\t', "    ")
}

fn text_lines(text: &str, width: u16, theme: &Theme, role: SemanticRole) -> Vec<Line<'static>> {
    display_text(text)
        .lines()
        .flat_map(|line| {
            wrap_line(
                Line::from(Span::styled(line.to_string(), theme.style(role))),
                width as usize,
                0,
                0,
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::components::test_util::{click, mouse};
    use std::time::Instant;

    fn agent(report: &str) -> RenderedSubAgent {
        RenderedSubAgent {
            subagent_id: "child".into(),
            profile_name: "explore".into(),
            status: SubAgentStatus::Completed,
            iteration: 3,
            message: "Completed".into(),
            report: report.into(),
            tokens_used: 1200,
            depth: 1,
            started_at: Instant::now(),
            last_update: Instant::now(),
            selected: false,
        }
    }

    fn frame(viewer: &mut AgentReportViewer, width: u16, height: u16) -> String {
        let area = Rect::new(0, 0, width, height);
        let mut buffer = Buffer::empty(area);
        viewer.render(area, &mut buffer);
        (0..height)
            .map(|row| {
                (0..width)
                    .map(|col| buffer[(col, row)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn long_reports_use_a_large_viewport_and_every_line_is_reachable() {
        let report = (0..80)
            .map(|row| format!("- report row {row:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        for (width, height) in [(80, 24), (120, 40)] {
            let mut viewer = AgentReportViewer::new(Theme::default_dark());
            viewer.show(agent(&report));
            let mut seen = frame(&mut viewer, width, height);
            assert!(seen.contains("Agent report") && seen.contains("report row 00"));
            assert!(viewer.panel.width >= width * 8 / 10);
            assert_eq!(viewer.panel.height, height - 2);
            for _ in 0..10 {
                viewer.handle_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
                seen.push_str(&frame(&mut viewer, width, height));
            }
            for row in 0..80 {
                assert!(
                    seen.contains(&format!("report row {row:02}")),
                    "missing row {row}"
                );
            }
            viewer.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
            let last = frame(&mut viewer, width, height);
            assert!(last.contains("report row 79"));
            assert!(!last.contains("report row 00"));
            viewer.handle_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
            assert!(frame(&mut viewer, width, height).contains("report row 00"));
            viewer.handle_mouse(mouse(
                MouseEventKind::ScrollDown,
                viewer.panel.x + 1,
                viewer.panel.y + 1,
            ));
            assert_eq!(viewer.scroll, 3);
            viewer.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
            assert_eq!(viewer.scroll, 2);
            viewer.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
            assert!(!viewer.is_visible());
        }
    }

    #[test]
    fn resize_reflows_and_clamps_without_losing_the_report() {
        let report = (0..60)
            .map(|row| format!("- row {row:02}: {}", "word ".repeat(12)))
            .collect::<Vec<_>>()
            .join("\n");
        let mut viewer = AgentReportViewer::new(Theme::default_dark());
        viewer.show(agent(&report));
        frame(&mut viewer, 80, 24);
        viewer.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        assert!(frame(&mut viewer, 120, 40).contains("row 59"));
        frame(&mut viewer, 1, 1);
        assert!(frame(&mut viewer, 80, 24).contains("Agent report"));
        viewer.handle_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        assert!(frame(&mut viewer, 80, 24).contains("row 00"));
        viewer.handle_mouse(click(0, 0));
        assert!(!viewer.is_visible());
    }

    #[test]
    fn completion_updates_only_the_open_agent_and_keeps_the_report_isolated() {
        let mut fleet = FleetView::new(Theme::default_dark());
        fleet.add_subagent("child".into(), "explore".into(), 1);
        fleet.add_subagent("other".into(), "explore".into(), 1);
        let mut viewer = AgentReportViewer::new(Theme::default_dark());
        viewer.show(fleet.agent("child").unwrap().clone());
        assert!(frame(&mut viewer, 80, 24).contains("Starting..."));
        for (id, report) in [("other", "Unrelated report"), ("child", "Final report")] {
            let event = Event::SubAgentComplete(crate::events::SubAgentComplete {
                subagent_id: id.into(),
                todo_id: "todo".into(),
                summary: "Completed".into(),
                tokens_used: 100,
                result: crate::events::ToolResult {
                    id: "result".into(),
                    name: "subagent".into(),
                    args: serde_json::json!({}),
                    output: report.into(),
                    ok: true,
                    duration_ms: 1,
                    truncated: false,
                    exit_code: Some(0),
                    timed_out: false,
                    cancelled: false,
                    images: Vec::new(),
                },
                ts: 1,
            });
            fleet.handle_event(&event);
            viewer.handle_event(&event, &fleet);
            let text = frame(&mut viewer, 80, 24);
            assert!(!text.contains("Unrelated report"));
        }
        assert!(frame(&mut viewer, 80, 24).contains("Final report"));
        assert_eq!(viewer.agent.as_ref().unwrap().subagent_id, "child");
    }

    #[cfg(feature = "markdown")]
    #[test]
    fn plain_text_mode_matches_the_conversation_preference() {
        let mut viewer = AgentReportViewer::new(Theme::default_dark());
        viewer.show(agent("# Findings\n\n**Conclusion:** done."));
        viewer.set_render_mode(super::super::RenderMode::Plain);
        assert!(frame(&mut viewer, 80, 24).contains("# Findings"));
        viewer.set_render_mode(super::super::RenderMode::Auto);
        let markdown = frame(&mut viewer, 80, 24);
        assert!(markdown.contains("Findings") && !markdown.contains("# Findings"));
        assert!(!markdown.contains("**Conclusion:**"));
    }
}
