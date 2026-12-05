//! Status bar component — always visible status per tui-design.md §5.6.
//!
//! One row, left to right: model name, tokens in/out, cost estimate, retry count (only
//! when there were retries), MCP chip, permission mode.

use super::model_picker::ModelSource;
use crate::events::Status;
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
    model_sources: Vec<ModelSource>,
    current_model: Option<String>,
    model_display: Option<(String, String)>,
    model_refresh: Instant,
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
            model_sources: Vec::new(),
            current_model: None,
            model_display: None,
            model_refresh: Instant::now(),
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

    /// Update the status from an event.
    pub fn update(&mut self, status: Status) {
        self.status = Some(status);
        self.refresh_model_display();
    }

    pub fn set_model_sources(&mut self, sources: Vec<ModelSource>) {
        self.model_sources = sources;
        self.refresh_model_display();
    }

    pub fn set_current_model(&mut self, name: &str) {
        self.current_model = Some(name.to_string());
        self.refresh_model_display();
    }

    fn refresh_model_display(&mut self) {
        self.model_refresh = Instant::now();
        self.model_display = self.status.as_ref().and_then(|status| {
            let selected = self.current_model.as_deref().unwrap_or(&status.model);
            self.model_sources.iter().find_map(|source| {
                source
                    .cached_display_name(selected)
                    .map(|display| (status.model.clone(), display))
            })
        });
    }

    /// Set the width for layout calculations.
    pub fn set_width(&mut self, width: u16) {
        self.width = width;
    }

    /// Render the status bar.
    pub fn render(&mut self, area: RRect, buf: &mut Buffer) {
        self.last_render = Instant::now();
        if self.model_refresh.elapsed() >= std::time::Duration::from_secs(1) {
            self.refresh_model_display();
        }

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
        let mut spans = vec![Span::styled(
            self.model_display
                .as_ref()
                .filter(|(id, _)| id == &status.model)
                .map_or_else(|| status.model.clone(), |(_, name)| name.clone()),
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
            "m  tokens: 10/2  cost est: $0.0000"
        );
        s.retries = 2;
        assert!(text(&bar.build_line(&s)).ends_with("  retries: 2"));
    }

    #[test]
    fn line_shows_cached_input_tokens_next_to_input_and_output() {
        let bar = StatusBar::default();
        let mut s = status();
        s.cache_read_tokens = 3;
        assert!(text(&bar.build_line(&s)).starts_with("m  tokens: 10 (3 cached)/2"));
    }

    #[test]
    fn status_uses_selected_provider_label_and_refreshes_without_changing_event_ids() {
        use crate::config::{Config, ProviderSection};
        use crate::model::list::{ListedModel, listing_cache_file_path, write_cached_listing};
        let urls = ["first", "second"]
            .map(|name| format!("https://status-{name}-{}.example/v1", uuid::Uuid::new_v4()));
        let section = |url: &str| ProviderSection {
            kind: Some("openai-compatible".into()),
            base_url: Some(url.into()),
            api_key: Some("test-key".into()),
            ..Default::default()
        };
        let config = Config {
            provider: Some(section(&urls[0])),
            providers: std::collections::HashMap::from([("second".into(), section(&urls[1]))]),
            ..Default::default()
        };
        let mut bar = StatusBar::default();
        bar.set_model_sources(ModelSource::from_config(&config));
        bar.set_current_model("second/opaque-id");
        let mut s = status();
        s.model = "opaque-id".into();
        bar.update(s.clone());
        assert!(text(&bar.build_line(&s)).starts_with("opaque-id "));
        for (url, name) in urls.iter().zip(["Wrong Provider", "Friendly Model"]) {
            write_cached_listing(
                url,
                &[ListedModel {
                    id: "opaque-id".into(),
                    name: Some(name.into()),
                    ..Default::default()
                }],
            )
            .unwrap();
        }
        bar.model_refresh = Instant::now() - std::time::Duration::from_secs(2);
        for (width, height) in [(80, 24), (120, 40)] {
            let area = RRect::new(0, height - 1, width, 1);
            let mut buf = Buffer::empty(area);
            bar.render(area, &mut buf);
            let rendered: String = buf.content().iter().map(|cell| cell.symbol()).collect();
            assert!(rendered.starts_with("Friendly Model "));
            assert!(!rendered.contains("Wrong Provider"));
        }
        assert_eq!(bar.status.as_ref().unwrap().model, "opaque-id");
        bar.set_current_model("opaque-id");
        bar.update(s.clone());
        assert!(text(&bar.build_line(&s)).starts_with("Wrong Provider "));
        s.model = "unknown".into();
        bar.set_current_model("unknown");
        bar.update(s.clone());
        assert!(text(&bar.build_line(&s)).starts_with("unknown "));
        for url in urls {
            std::fs::remove_file(listing_cache_file_path(&url).unwrap()).unwrap();
        }
    }

    #[test]
    fn line_shows_reasoning_suffix_only_when_set_at_both_widths() {
        let mut bar = StatusBar::default();
        let mut s = status();
        s.reasoning = Some("xhigh".into());
        for width in [80, 120] {
            bar.set_width(width);
            assert!(text(&bar.build_line(&s)).starts_with("m (xhigh)  tokens:"));
        }
        s.reasoning = None;
        assert_eq!(
            text(&bar.build_line(&s)),
            "m  tokens: 10/2  cost est: $0.0000"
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
