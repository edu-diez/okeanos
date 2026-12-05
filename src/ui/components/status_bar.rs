//! Status bar component — always visible status per tui-design.md §5.6.
//!
//! One row, left to right: model name, tokens in/out, cost estimate, retry count (only
//! when there were retries), MCP chip, permission mode.

use crate::events::Status;
use crate::model::model_display_name;
use crate::ui::theme::{SemanticRole, Theme};
use ratatui::{
    buffer::Buffer,
    layout::{Alignment, Rect as RRect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Widget},
};
use std::sync::Arc;
use std::time::Instant;

/// Below this width the MCP chip drops its tool count.
const NARROW: u16 = 100;

/// Status bar component.
#[derive(Debug)]
pub struct StatusBar {
    status: Option<Status>,
    theme: Arc<Theme>,
    reduced_motion: bool,
    last_render: Instant,
    permission: Option<crate::harness::ModeHandle>,
    width: u16,
    /// Verbatim model display name from the provider listing, when known.
    /// Takes precedence over formatting `status.model` from the ID.
    model_display_name: Option<String>,
}

impl StatusBar {
    pub fn new(theme: Arc<Theme>) -> Self {
        let reduced_motion = theme.reduced_motion.enabled;
        Self {
            status: None,
            theme,
            reduced_motion,
            last_render: Instant::now(),
            permission: None,
            width: 80,
            model_display_name: None,
        }
    }

    /// Show the live permission mode (Shift+Tab cycles it).
    pub fn set_permission_mode(&mut self, handle: crate::harness::ModeHandle) {
        self.permission = Some(handle);
    }

    fn permission_span(&self) -> Option<Span<'static>> {
        let mode = self.permission.as_ref()?.get();
        let role = match mode {
            crate::harness::PermissionMode::Yolo => SemanticRole::Error,
            crate::harness::PermissionMode::Default => SemanticRole::CanvasMuted,
            _ => SemanticRole::Tool,
        };
        Some(Span::styled(format!("[{mode}]"), self.theme.style(role)))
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

    /// Set the verbatim model display name from the provider listing, when known.
    /// Takes precedence over formatting `status.model` from the ID.
    pub fn set_model_display_name(&mut self, name: Option<String>) {
        self.model_display_name = name;
    }

    /// Update the status from an event.
    pub fn update(&mut self, status: Status) {
        self.status = Some(status);
    }

    /// Set the width for layout calculations.
    pub fn set_width(&mut self, width: u16) {
        self.width = width;
    }

    /// Render the status bar.
    pub fn render(&mut self, area: RRect, buf: &mut Buffer) {
        self.last_render = Instant::now();

        let Some(status) = &self.status else {
            return;
        };
        Paragraph::new(self.build_line(status))
            .style(self.theme.style(SemanticRole::CanvasBg))
            .alignment(Alignment::Left)
            .render(area, buf);
    }

    /// The single status line. Elapsed time and the interactive/headless mode are not
    /// shown: they are in the `status` event for headless/RPC consumers.
    fn build_line(&self, status: &Status) -> Line<'static> {
        let muted = self.theme.style(SemanticRole::CanvasMuted);
        // Use the provider-listing verbatim name when known, otherwise format the ID.
        let model_name = self
            .model_display_name
            .clone()
            .unwrap_or_else(|| model_display_name(None, &status.model));
        let mut spans = vec![Span::styled(
            model_name,
            self.theme
                .style(SemanticRole::Tool)
                .add_modifier(Modifier::BOLD),
        )];
        if let Some(reasoning) = &status.reasoning {
            spans.extend([
                Span::raw(" "),
                Span::styled(
                    format!("({reasoning})"),
                    self.theme.style(SemanticRole::CanvasMuted),
                ),
            ]);
        }
        spans.extend([
            Span::raw("  "),
            Span::styled("tokens: ", muted),
            Span::styled(
                status.tokens_in.to_string(),
                self.theme.style(SemanticRole::CanvasFg),
            ),
        ]);
        if status.cache_read_tokens > 0 {
            spans.extend([
                Span::raw(" ("),
                Span::styled(
                    format!("{} cached", status.cache_read_tokens),
                    self.theme.style(SemanticRole::CanvasFg),
                ),
                Span::raw(")"),
            ]);
        }
        spans.extend([
            Span::raw("/"),
            Span::styled(
                status.tokens_out.to_string(),
                self.theme.style(SemanticRole::CanvasFg),
            ),
            Span::raw("  "),
            Span::styled("cost est: ", muted),
            Span::styled(
                format!("${:.4}", status.cost_usd),
                self.cost_style(status.cost_usd),
            ),
        ]);
        if status.retries > 0 {
            spans.extend([
                Span::raw("  "),
                Span::styled("retries: ", muted),
                Span::styled(status.retries.to_string(), self.retry_style(status.retries)),
            ]);
        }
        spans.extend(self.mcp_spans(status, self.width >= NARROW, "  "));
        if let Some(permission) = self.permission_span() {
            spans.extend([Span::raw("  "), permission]);
        }
        Line::from(spans)
    }

    /// MCP availability chip (empty when no MCP servers); glyph + count so it never relies on color alone.
    fn mcp_spans(
        &self,
        status: &Status,
        with_tools: bool,
        sep: &'static str,
    ) -> Vec<Span<'static>> {
        let Some(m) = status.mcp else {
            return Vec::new();
        };
        let (glyph, role) = if m.active == m.servers {
            ("✓", SemanticRole::Ok)
        } else if m.active == 0 {
            ("✗", SemanticRole::Error)
        } else {
            ("⚠", SemanticRole::Warn)
        };
        let text = if with_tools {
            format!("{glyph} {}/{} ({} tools)", m.active, m.servers, m.tools)
        } else {
            format!("{glyph}{}/{}", m.active, m.servers)
        };
        vec![
            Span::raw(sep),
            Span::styled("mcp: ", self.theme.style(SemanticRole::CanvasMuted)),
            Span::styled(text, self.theme.style(role)),
        ]
    }

    /// Cost color style based on amount.
    fn cost_style(&self, cost: f64) -> Style {
        if cost > 1.0 {
            self.theme.style(SemanticRole::Error)
        } else if cost > 0.10 {
            self.theme.style(SemanticRole::Warn)
        } else {
            self.theme.style(SemanticRole::Ok)
        }
    }

    /// Retry count color style.
    fn retry_style(&self, retries: u32) -> Style {
        if retries > 5 {
            self.theme.style(SemanticRole::Error)
        } else {
            self.theme.style(SemanticRole::Warn)
        }
    }
}

impl Default for StatusBar {
    fn default() -> Self {
        Self::new(Theme::default_dark())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::McpSummary;

    fn status() -> Status {
        Status {
            model: "m".into(),
            provider_configured: true,
            tokens_in: 10,
            cache_read_tokens: 0,
            tokens_out: 2,
            cost_usd: 0.0,
            elapsed_ms: 65_000,
            retries: 0,
            mode: "default".into(),
            mcp: None,
            reasoning: None,
        }
    }

    fn text(line: &Line) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn line_has_no_elapsed_or_mode_and_shows_retries_only_when_any() {
        let bar = StatusBar::default();
        let mut s = status();
        assert_eq!(
            text(&bar.build_line(&s)),
            "M  tokens: 10/2  cost est: $0.0000"
        );
        s.retries = 2;
        assert!(text(&bar.build_line(&s)).ends_with("  retries: 2"));
    }

    #[test]
    fn line_shows_cached_input_tokens_next_to_input_and_output() {
        let bar = StatusBar::default();
        let mut s = status();
        s.cache_read_tokens = 3;
        assert!(text(&bar.build_line(&s)).starts_with("M  tokens: 10 (3 cached)/2"));
    }

    #[test]
    fn line_shows_reasoning_suffix_only_when_set_at_both_widths() {
        let mut bar = StatusBar::default();
        let mut s = status();
        s.reasoning = Some("xhigh".into());
        for width in [80, 120] {
            bar.set_width(width);
            assert!(text(&bar.build_line(&s)).starts_with("M (xhigh)  tokens:"));
        }
        s.reasoning = None;
        assert_eq!(
            text(&bar.build_line(&s)),
            "M  tokens: 10/2  cost est: $0.0000"
        );
    }

    #[test]
    fn test_mcp_chip() {
        let bar = StatusBar::default();
        let mut s = status();
        assert!(bar.mcp_spans(&s, true, " ").is_empty());

        let chip = |s: &Status, tools| {
            bar.mcp_spans(s, tools, " ")
                .iter()
                .map(|s| s.content.to_string())
                .collect::<String>()
        };
        let summary = |active| McpSummary {
            servers: 2,
            active,
            tools: 14,
        };
        s.mcp = Some(summary(2));
        assert_eq!(chip(&s, true), " mcp: ✓ 2/2 (14 tools)");
        assert_eq!(chip(&s, false), " mcp: ✓2/2");
        s.mcp = Some(summary(1));
        assert!(chip(&s, false).contains("⚠1/2"));
        s.mcp = Some(summary(0));
        assert!(chip(&s, false).contains("✗0/2"));
    }
}
