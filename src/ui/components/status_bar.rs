//! Status bar component — always visible status per tui-design.md §5.6.
//!
//! One row: model, current context estimate, cost, retries, MCP chip and non-default permissions.

use super::model_picker::ModelSource;
use super::overlay::{self, Tone};
use crate::context::ContextBreakdown;
use crate::events::Status;
use crate::ui::theme::{SemanticRole, Theme};
use ratatui::{
    buffer::Buffer,
    layout::{Alignment, Rect as RRect},
    style::Style,
    text::{Line, Span},
    widgets::{Paragraph, Widget},
};
use std::sync::Arc;
use std::time::Instant;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Below this width the MCP chip drops its tool count and the context meter is hidden.
const NARROW: u16 = 100;
/// Left padding before the first segment.
const PAD: &str = " ";
/// Gap between segments.
const SEP: &str = "   ";
const METER_CELLS: usize = 5;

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
    mcp_hit: RRect,
    context_hit: RRect,
    mcp_open: bool,
    context_open: bool,
    mcp_scroll: usize,
    context_lines: Vec<String>,
    context_scroll: usize,
    context_total_rows: usize,
    mcp_panel: RRect,
    mcp_visible_rows: usize,
    context_panel: RRect,
    context_visible_rows: usize,
    context_snapshot: Option<Arc<std::sync::RwLock<ContextBreakdown>>>,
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
            mcp_hit: RRect::default(),
            context_hit: RRect::default(),
            mcp_open: false,
            context_open: false,
            mcp_scroll: 0,
            context_lines: Vec::new(),
            context_scroll: 0,
            context_total_rows: 0,
            mcp_panel: RRect::default(),
            mcp_visible_rows: 0,
            context_panel: RRect::default(),
            context_visible_rows: 0,
            context_snapshot: None,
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
            crate::harness::PermissionMode::Default => return None,
            _ => SemanticRole::Tool,
        };
        Some(Span::styled(
            format!("permissions: {mode}"),
            self.theme.style(role),
        ))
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

    pub fn set_context_snapshot(&mut self, snapshot: Arc<std::sync::RwLock<ContextBreakdown>>) {
        self.context_snapshot = Some(snapshot);
    }

    /// Return the active tier override if the running tier came from configuration (`None` = auto).
    pub fn current_tier_override(&self) -> Option<crate::model::ModelTier> {
        let status = self.status.as_ref()?;
        if status.tier_source == Some(crate::events::ModelTierSource::Config) {
            status.tier
        } else {
            None
        }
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
        self.width = area.width;
        self.mcp_hit = RRect::default();
        self.context_hit = RRect::default();
        if self.model_refresh.elapsed() >= std::time::Duration::from_secs(1) {
            self.refresh_model_display();
        }

        let Some(status) = &self.status else {
            return;
        };
        let line = self.build_line(status);
        let mut x = area.x;
        for (index, span) in line.spans.iter().enumerate() {
            // Context is formatted as "~X (Y%)" - contains a parenthesis
            // Cost is formatted as "~$X.XX" - contains a dollar sign
            if (span.content.starts_with('~') && span.content.contains('('))
                || span.content == "context unavailable"
            {
                self.context_hit = RRect::new(
                    x.min(area.right()),
                    area.y,
                    (span.width() as u16).min(area.right().saturating_sub(x)),
                    area.height.min(1),
                );
            }
            if span.content == "mcp: " {
                let width = span.width() + line.spans.get(index + 1).map_or(0, Span::width);
                self.mcp_hit = RRect::new(
                    x.min(area.right()),
                    area.y,
                    (width as u16).min(area.right().saturating_sub(x)),
                    area.height.min(1),
                );
                break;
            }
            x = x.saturating_add(span.width() as u16);
        }
        Paragraph::new(line)
            .style(
                self.theme
                    .style_bg(SemanticRole::CanvasFg, SemanticRole::CanvasBg),
            )
            .alignment(Alignment::Left)
            .render(area, buf);
    }

    /// The single status line. Elapsed time and the interactive/headless mode are not
    /// shown: they are in the `status` event for headless/RPC consumers.
    fn build_line(&self, status: &Status) -> Line<'static> {
        let muted = self.theme.style(SemanticRole::CanvasMuted);
        let percent = status
            .context
            .filter(|context| context.cap_tokens > 0)
            .map(|context| context.used_tokens as f64 * 100.0 / context.cap_tokens as f64);
        let context = match (status.context, percent) {
            (Some(context), Some(percent)) => format!(
                "~{} ({percent:.0}%)",
                Self::compact_tokens(context.used_tokens)
            ),
            _ => "context unavailable".to_string(),
        };
        let mut tail = vec![
            Span::raw(SEP),
            Span::styled(context, self.theme.style(SemanticRole::CanvasFg)),
        ];
        let meter_start = tail.len();
        if let Some(percent) = percent.filter(|_| self.width >= NARROW) {
            tail.extend(self.meter_spans(percent));
        }
        let meter_end = tail.len();
        tail.extend([
            Span::raw(SEP),
            Span::styled(
                format!("~${:.2}", status.cost_usd),
                self.cost_style(status.cost_usd),
            ),
        ]);
        let mut retry_start = tail.len();
        if status.retries > 0 {
            tail.extend([
                Span::raw(SEP),
                Span::styled("retries: ", muted),
                Span::styled(status.retries.to_string(), self.retry_style(status.retries)),
            ]);
        }
        let mut retry_end = tail.len();
        tail.extend(self.mcp_spans(status, SEP));
        if let Some(permission) = self.permission_span() {
            tail.extend([Span::raw(SEP), permission]);
        }
        let crowded =
            |tail: &[Span]| tail.iter().map(Span::width).sum::<usize>() + 10 > self.width as usize;
        if crowded(&tail) && meter_end > meter_start {
            tail.drain(meter_start..meter_end);
            retry_start -= meter_end - meter_start;
            retry_end -= meter_end - meter_start;
        }
        if crowded(&tail) {
            tail.drain(retry_start..retry_end);
        }
        let model = self
            .model_display
            .as_ref()
            .filter(|(id, _)| id == &status.model)
            .map_or_else(
                || {
                    self.current_model
                        .as_deref()
                        .unwrap_or(status.model.as_str())
                },
                |(_, name)| name.as_str(),
            );
        let mut reasoning = status
            .reasoning
            .as_ref()
            .map(|level| format!(" ({level})"))
            .unwrap_or_default();
        let mut tier = status
            .tier
            .map(|tier| format!(" tier {tier} "))
            .unwrap_or_default();
        let mut budget = (self.width as usize)
            .saturating_sub(PAD.width() + tail.iter().map(Span::width).sum::<usize>());
        if tier.width() + SEP.width() >= budget {
            tier.clear();
        }
        if !tier.is_empty() {
            budget = budget.saturating_sub(tier.width() + SEP.width());
        }
        if reasoning.width() >= budget {
            reasoning.clear();
        }
        let mut spans = vec![
            Span::raw(PAD),
            Span::styled(
                Self::ellipsize(model, budget.saturating_sub(reasoning.width())),
                self.theme.style(SemanticRole::Accent),
            ),
        ];
        spans.push(Span::styled(reasoning, muted));
        if !tier.is_empty() {
            spans.push(Span::raw(SEP));
            spans.push(Span::styled(
                tier,
                self.theme
                    .style_bg(SemanticRole::CanvasMuted, SemanticRole::Surface),
            ));
        }
        spans.extend(tail);
        Line::from(spans)
    }

    /// The five-cell context meter, one cell per 20%, warn from 85% and error from 95%.
    fn meter_spans(&self, percent: f64) -> [Span<'static>; 2] {
        let filled = ((percent / 20.0).ceil() as usize).min(METER_CELLS);
        let role = if percent >= 95.0 {
            SemanticRole::Error
        } else if percent >= 85.0 {
            SemanticRole::Warn
        } else {
            SemanticRole::Accent
        };
        [
            Span::styled(format!(" {}", "▰".repeat(filled)), self.theme.style(role)),
            Span::styled(
                "▱".repeat(METER_CELLS - filled),
                self.theme.style(SemanticRole::Faint),
            ),
        ]
    }

    /// MCP availability chip (empty when no MCP servers); glyph + count so it never relies on color alone.
    fn mcp_spans(&self, status: &Status, sep: &'static str) -> Vec<Span<'static>> {
        let Some(m) = status.mcp.as_ref().filter(|m| m.servers > 0) else {
            return Vec::new();
        };
        let (glyph, role) = if m.active == m.servers {
            ("✓", SemanticRole::Ok)
        } else if m.active == 0 {
            ("✗", SemanticRole::Error)
        } else {
            ("⚠", SemanticRole::Warn)
        };
        let text = format!("{glyph} {}/{}", m.active, m.servers);
        vec![
            Span::raw(sep),
            Span::styled("mcp: ", self.theme.style(SemanticRole::CanvasMuted)),
            Span::styled(text, self.theme.style(role)),
        ]
    }

    pub fn is_mcp_open(&self) -> bool {
        self.mcp_open
    }

    pub fn is_context_open(&self) -> bool {
        self.context_open
    }

    pub fn is_popup_open(&self) -> bool {
        self.mcp_open || self.context_open
    }

    pub fn show_context(&mut self, breakdown: Option<ContextBreakdown>) {
        self.mcp_open = false;
        self.context_lines = breakdown.map_or_else(
            || vec!["Context breakdown is not available yet.".to_string()],
            |report| Self::context_breakdown_lines(&report),
        );
        self.context_total_rows = self.context_lines.len();
        self.context_open = true;
        self.context_scroll = 0;
    }

    fn context_breakdown_lines(report: &ContextBreakdown) -> Vec<String> {
        let share = |tokens: usize, percent: f64| {
            format!("~{} tokens ({percent:.1}%)", Self::compact_tokens(tokens))
        };
        let mut lines = vec![
            format!(
                "Next request: ~{} / {} tokens ({:.1}% of context)",
                Self::compact_tokens(report.total_tokens),
                Self::compact_tokens(report.context_cap_tokens),
                report.total_percent_of_cap
            ),
            String::new(),
            format!(
                "System prompt: {}",
                share(
                    report.system_prompt.tokens,
                    report.system_prompt.percent_of_cap
                )
            ),
            format!(
                "Conversation history: {}",
                share(
                    report.conversation_history.tokens,
                    report.conversation_history.percent_of_cap
                )
            ),
            format!(
                "Tool schemas ({} tools): {}",
                report.tools.len(),
                share(
                    report.tool_schemas.tokens,
                    report.tool_schemas.percent_of_cap
                )
            ),
        ];
        if !report.tool_schemas_native {
            lines.push("  Text-tool estimate; included in system prompt.".into());
        }
        lines.extend([
            String::new(),
            "System prompt details (included above):".into(),
        ]);
        if report.project_instructions.is_empty() {
            lines.push("  Project instructions: none".into());
        } else {
            lines.push("  Project instructions:".into());
            for instruction in &report.project_instructions {
                let omitted = if instruction.omitted_bytes > 0 {
                    format!("; {} bytes omitted", instruction.omitted_bytes)
                } else {
                    String::new()
                };
                lines.push(format!(
                    "    {}: {}{omitted}",
                    instruction.path,
                    share(instruction.tokens, instruction.percent_of_cap)
                ));
            }
        }
        lines.push(format!(
            "  Memory index: {}",
            share(
                report.memory_index.tokens,
                report.memory_index.percent_of_cap
            )
        ));
        lines.push(format!(
            "  Skills index: {}",
            share(
                report.skills_index.tokens,
                report.skills_index.percent_of_cap
            )
        ));
        if !report.tools.is_empty() {
            lines.extend([String::new(), "Tool schema details:".into()]);
            for tool in &report.tools {
                lines.push(format!(
                    "  {}: {}",
                    tool.name,
                    share(tool.tokens, tool.percent_of_cap)
                ));
            }
        }
        lines.extend([
            String::new(),
            "Percentages are of the context limit; estimates may not add up.".into(),
        ]);
        lines
    }

    pub fn show_mcp(&mut self) {
        self.context_open = false;
        self.mcp_open = true;
        self.mcp_scroll = 0;
    }

    pub fn handle_mcp_key(&mut self, key: crossterm::event::KeyEvent) -> bool {
        use crossterm::event::{KeyCode, KeyModifiers};
        if !self.is_popup_open() {
            return false;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Enter => self.close_popups(),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.close_popups()
            }
            KeyCode::Up => {
                if self.context_open {
                    self.context_scroll = self.context_scroll.saturating_sub(1);
                } else {
                    self.mcp_scroll = self.mcp_scroll.saturating_sub(1);
                }
            }
            KeyCode::Down => self.scroll_popup(1),
            KeyCode::PageUp => {
                let rows = if self.context_open {
                    self.context_visible_rows
                } else {
                    self.mcp_visible_rows
                };
                if self.context_open {
                    self.context_scroll = self.context_scroll.saturating_sub(rows);
                } else {
                    self.mcp_scroll = self.mcp_scroll.saturating_sub(rows);
                }
            }
            KeyCode::PageDown => {
                let rows = if self.context_open {
                    self.context_visible_rows
                } else {
                    self.mcp_visible_rows
                };
                self.scroll_popup(rows);
            }
            KeyCode::Home => {
                if self.context_open {
                    self.context_scroll = 0;
                } else {
                    self.mcp_scroll = 0;
                }
            }
            KeyCode::End => self.scroll_popup(usize::MAX),
            _ => {}
        }
        true
    }

    pub(in crate::ui) fn close_popups(&mut self) {
        self.mcp_open = false;
        self.context_open = false;
    }

    fn scroll_popup(&mut self, rows: usize) {
        if self.context_open {
            self.context_scroll = self.context_scroll.saturating_add(rows).min(
                self.context_total_rows
                    .saturating_sub(self.context_visible_rows.max(1)),
            );
        } else {
            self.scroll_mcp(rows);
        }
    }

    pub fn handle_mcp_mouse(&mut self, mouse: crossterm::event::MouseEvent) -> bool {
        use crossterm::event::{MouseButton, MouseEventKind};
        if self.is_popup_open() {
            let panel = if self.context_open {
                self.context_panel
            } else {
                self.mcp_panel
            };
            match mouse.kind {
                MouseEventKind::Down(MouseButton::Left)
                    if !super::rect_contains(panel, mouse.column, mouse.row) =>
                {
                    self.close_popups();
                }
                MouseEventKind::ScrollUp => {
                    if self.context_open {
                        self.context_scroll = self.context_scroll.saturating_sub(1);
                    } else {
                        self.mcp_scroll = self.mcp_scroll.saturating_sub(1);
                    }
                }
                MouseEventKind::ScrollDown => self.scroll_popup(1),
                _ => {}
            }
            return true;
        }
        if mouse.kind == MouseEventKind::Down(MouseButton::Left)
            && super::rect_contains(self.context_hit, mouse.column, mouse.row)
        {
            let report = self
                .context_snapshot
                .as_ref()
                .map(|snapshot| snapshot.read().unwrap_or_else(|e| e.into_inner()).clone());
            self.show_context(report);
            return true;
        }
        if mouse.kind == MouseEventKind::Down(MouseButton::Left)
            && super::rect_contains(self.mcp_hit, mouse.column, mouse.row)
        {
            self.show_mcp();
            return true;
        }
        false
    }

    fn mcp_servers(&self) -> &[crate::events::McpServerInfo] {
        self.status
            .as_ref()
            .and_then(|s| s.mcp.as_ref())
            .map(|m| m.enabled_servers.as_slice())
            .unwrap_or_default()
    }

    fn scroll_mcp(&mut self, rows: usize) {
        self.mcp_scroll = self.mcp_scroll.saturating_add(rows).min(
            self.mcp_servers()
                .len()
                .saturating_sub(self.mcp_visible_rows.max(1)),
        );
    }

    pub fn render_mcp_popup(&mut self, area: RRect, buf: &mut Buffer) {
        if !self.mcp_open {
            return;
        }
        let width = area.width.saturating_sub(2).min(48);
        let height =
            (self.mcp_servers().len().clamp(1, 10) as u16 + 4).min(area.height.saturating_sub(1));
        let panel = RRect::new(
            self.mcp_hit
                .x
                .max(area.x)
                .min(area.right().saturating_sub(width)),
            area.bottom().saturating_sub(height + 1).max(area.y),
            width,
            height,
        );
        self.mcp_panel = panel;
        self.mcp_visible_rows = panel.height.saturating_sub(overlay::chrome_height()) as usize;
        self.scroll_mcp(0);
        let total = self.mcp_servers().len();
        let hint = format!(
            "{}/{total} · ↑/↓ scroll · Esc close",
            if total == 0 { 0 } else { self.mcp_scroll + 1 }
        );
        let inner = overlay::modal_frame(
            buf,
            panel,
            "Enabled MCP servers",
            Some(&hint),
            Tone::Normal,
            &self.theme,
        );
        let servers = self.mcp_servers();
        let mut lines: Vec<Line<'static>> = servers
            .iter()
            .skip(self.mcp_scroll)
            .take(self.mcp_visible_rows)
            .map(|server| {
                let (glyph, role, suffix) = if server.tools > 0 {
                    ("✓ ", SemanticRole::Ok, format!(" · {} tools", server.tools))
                } else {
                    (
                        "- ",
                        SemanticRole::CanvasMuted,
                        " · no tools available".to_string(),
                    )
                };
                let name = Self::ellipsize(
                    &server.name,
                    (inner.width as usize).saturating_sub(2 + suffix.width()),
                );
                Line::from(vec![
                    Span::styled(glyph, self.theme.style(role)),
                    Span::styled(name, self.theme.style(SemanticRole::CanvasFg)),
                    Span::styled(suffix, self.theme.style(SemanticRole::CanvasMuted)),
                ])
            })
            .collect();
        if servers.is_empty() {
            let has_servers = self
                .status
                .as_ref()
                .and_then(|s| s.mcp.as_ref())
                .is_some_and(|m| m.servers > 0);
            lines.push(Line::from(if has_servers {
                "Server details unavailable."
            } else {
                "No enabled MCP servers."
            }));
        }
        Paragraph::new(lines).render(inner, buf);
    }

    pub fn render_context_popup(&mut self, area: RRect, buf: &mut Buffer) {
        if !self.context_open {
            return;
        }
        let width = area.width.saturating_sub(2).min(76);
        let content_width = width.saturating_sub(overlay::chrome_width(&self.theme)) as usize;
        let lines: Vec<Line> = self
            .context_lines
            .iter()
            .flat_map(|line| {
                let text: String = line
                    .chars()
                    .map(|ch| if ch.is_control() { '·' } else { ch })
                    .collect();
                let indent = text.len() - text.trim_start_matches(' ').len();
                let style = if text.starts_with("Next request:") {
                    self.theme.style(SemanticRole::Tool)
                } else {
                    self.theme.style(SemanticRole::CanvasFg)
                };
                super::wrap_line(
                    Line::from(Span::styled(text, style)),
                    content_width,
                    0,
                    indent,
                )
            })
            .collect();
        self.context_total_rows = lines.len();
        let height = (lines.len().clamp(1, 12) as u16 + 4).min(area.height.saturating_sub(1));
        let panel = RRect::new(
            self.context_hit
                .x
                .max(area.x)
                .min(area.right().saturating_sub(width)),
            area.bottom().saturating_sub(height + 1).max(area.y),
            width,
            height,
        );
        self.context_panel = panel;
        self.context_visible_rows = panel.height.saturating_sub(overlay::chrome_height()) as usize;
        self.scroll_popup(0);
        let hint = format!(
            "{}/{} · ↑/↓ scroll · Esc close",
            self.context_scroll + 1,
            self.context_total_rows
        );
        let inner = overlay::modal_frame(
            buf,
            panel,
            "Context breakdown",
            Some(&hint),
            Tone::Normal,
            &self.theme,
        );
        let lines = lines
            .into_iter()
            .skip(self.context_scroll)
            .take(self.context_visible_rows)
            .collect::<Vec<_>>();
        Paragraph::new(lines).render(inner, buf);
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

    fn compact_tokens(tokens: usize) -> String {
        if tokens >= 1_000_000 {
            format!("{:.1}M", tokens as f64 / 1_000_000.0)
        } else if tokens >= 1_000 {
            format!("{:.1}K", tokens as f64 / 1_000.0)
        } else {
            tokens.to_string()
        }
    }

    fn ellipsize(text: &str, width: usize) -> String {
        let text: String = text
            .chars()
            .map(|c| if c.is_control() { '·' } else { c })
            .collect();
        if text.width() <= width {
            return text;
        }
        if width == 0 {
            return String::new();
        }
        let mut used = 0;
        let mut cut: String = text
            .chars()
            .take_while(|c| {
                used += c.width().unwrap_or(0);
                used < width
            })
            .collect();
        cut.push('…');
        cut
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
            tier: None,
            tier_source: None,
            provider_configured: true,
            tokens_in: 10,
            cache_read_tokens: 0,
            tokens_out: 2,
            context: Some(crate::events::ContextUsage {
                used_tokens: 159_700,
                cap_tokens: 1_000_000,
            }),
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
        assert_eq!(text(&bar.build_line(&s)), " m   ~159.7K (16%)   ~$0.00");
        s.cost_usd = 1.236;
        assert_eq!(text(&bar.build_line(&s)), " m   ~159.7K (16%)   ~$1.24");
        s.retries = 2;
        assert!(text(&bar.build_line(&s)).ends_with("   retries: 2"));
    }

    #[test]
    fn context_meter_shows_at_wide_widths_and_escalates() {
        let mut bar = StatusBar::default();
        bar.set_width(120);
        let mut s = status();
        assert!(text(&bar.build_line(&s)).contains("~159.7K (16%) ▰▱▱▱▱   ~$0.00"));
        let meter_role = |bar: &StatusBar, s: &Status| {
            let line = bar.build_line(s);
            let span = line
                .spans
                .iter()
                .find(|span| span.content.contains('▰'))
                .unwrap()
                .clone();
            span.style.fg
        };
        s.context.as_mut().unwrap().used_tokens = 900_000;
        assert_eq!(
            meter_role(&bar, &s),
            Some(bar.theme.color(SemanticRole::Warn))
        );
        s.context.as_mut().unwrap().used_tokens = 960_000;
        assert_eq!(
            meter_role(&bar, &s),
            Some(bar.theme.color(SemanticRole::Error))
        );
        assert!(text(&bar.build_line(&s)).contains("▰▰▰▰▰"));
        bar.set_width(99);
        assert!(!text(&bar.build_line(&s)).contains('▰'));
    }

    #[test]
    fn tier_badge_fits_at_minimum_and_comfortable_widths() {
        for width in [80, 120] {
            let mut bar = StatusBar::default();
            bar.set_width(width);
            let mut s = status();
            s.tier = Some(crate::model::ModelTier::Small);
            s.tier_source = Some(crate::events::ModelTierSource::Classifier);
            let line = text(&bar.build_line(&s));
            assert!(line.contains("    tier small    ~"), "{line}");
            assert!(
                UnicodeWidthStr::width(line.as_str()) <= width as usize,
                "status overflows at width {width}: {line}"
            );
        }
    }

    #[test]
    fn context_popup_does_not_show_tier_when_data_is_unavailable() {
        let mut bar = StatusBar::default();
        let mut s = status();
        s.tier = Some(crate::model::ModelTier::Mid);
        s.tier_source = Some(crate::events::ModelTierSource::LearnedProfile);
        bar.update(s);
        bar.show_context(None);
        assert_eq!(
            bar.context_lines,
            ["Context breakdown is not available yet."]
        );
    }

    #[test]
    fn context_is_not_cumulative_tokens_or_cache_usage() {
        let bar = StatusBar::default();
        let mut s = status();
        s.cache_read_tokens = 3;
        s.tokens_in = 12_000_000;
        s.tokens_out = 1_000_000;
        assert_eq!(text(&bar.build_line(&s)), " m   ~159.7K (16%)   ~$0.00");
        s.context.as_mut().unwrap().used_tokens = 25_100;
        assert!(text(&bar.build_line(&s)).contains("~25.1K (3%)"));
        s.context = None;
        assert!(text(&bar.build_line(&s)).contains("context unavailable"));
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
            providers: std::collections::HashMap::from([
                ("default".into(), section(&urls[0])),
                ("second".into(), section(&urls[1])),
            ]),
            ..Default::default()
        };
        let mut bar = StatusBar::default();
        bar.set_model_sources(ModelSource::from_config(&config));
        bar.set_current_model("second/opaque-id");
        let mut s = status();
        s.model = "opaque-id".into();
        bar.update(s.clone());
        assert!(text(&bar.build_line(&s)).starts_with(" second/opaque-id "));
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
            assert!(rendered.starts_with(" Friendly Model "));
            assert!(!rendered.contains("Wrong Provider"));
        }
        assert_eq!(bar.status.as_ref().unwrap().model, "opaque-id");
        bar.set_current_model("default/opaque-id");
        bar.update(s.clone());
        assert!(text(&bar.build_line(&s)).starts_with(" Wrong Provider "));
        s.model = "unknown".into();
        bar.set_current_model("unknown");
        bar.update(s.clone());
        assert!(text(&bar.build_line(&s)).starts_with(" unknown "));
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
            assert!(text(&bar.build_line(&s)).starts_with(" m (xhigh)   ~159.7K (16%)"));
        }
        s.reasoning = None;
        bar.set_width(80);
        assert_eq!(text(&bar.build_line(&s)), " m   ~159.7K (16%)   ~$0.00");
    }

    #[test]
    fn test_mcp_chip() {
        let bar = StatusBar::default();
        let mut s = status();
        assert!(bar.mcp_spans(&s, " ").is_empty());

        let chip = |s: &Status| {
            bar.mcp_spans(s, " ")
                .iter()
                .map(|s| s.content.to_string())
                .collect::<String>()
        };
        let summary = |active| McpSummary {
            servers: 2,
            active,
            tools: 14,
            enabled_servers: Vec::new(),
        };
        s.mcp = Some(summary(2));
        assert_eq!(chip(&s), " mcp: ✓ 2/2");
        s.mcp = Some(summary(1));
        assert!(chip(&s).contains("⚠ 1/2"));
        s.mcp = Some(summary(0));
        assert!(chip(&s).contains("✗ 0/2"));
    }

    fn with_servers(count: usize) -> Status {
        let mut status = status();
        status.mcp = Some(McpSummary {
            servers: count as u32,
            active: count.saturating_sub(1) as u32,
            tools: count.saturating_sub(1) as u32 * 2,
            enabled_servers: (0..count)
                .map(|i| crate::events::McpServerInfo {
                    name: format!("server-{i}"),
                    tools: if i == 0 { 0 } else { 2 },
                })
                .collect(),
        });
        status
    }

    #[test]
    fn default_permissions_are_hidden_but_non_default_modes_stay_explicit() {
        use crate::harness::{ModeHandle, PermissionMode};
        let handle = ModeHandle::new(PermissionMode::Default);
        let mut bar = StatusBar::default();
        bar.set_permission_mode(handle.clone());
        assert!(!text(&bar.build_line(&status())).contains("default"));
        handle.set(PermissionMode::Yolo);
        let line = bar.build_line(&status());
        assert!(text(&line).ends_with("permissions: yolo"));
        assert_eq!(
            line.spans.last().unwrap().style,
            bar.theme.style(SemanticRole::Error)
        );
        let mut crowded = with_servers(3);
        crowded.model = "A model with a long display name".into();
        crowded.reasoning = Some("high".into());
        crowded.retries = 2;
        let line = bar.build_line(&crowded);
        assert!(line.width() <= 80, "{}", text(&line));
        assert!(text(&line).contains("⚠"));
        assert!(text(&line).ends_with("permissions: yolo"));
    }

    #[test]
    fn chip_hit_region_follows_actual_layout_and_popup_fits_both_reference_frames() {
        use crate::ui::components::test_util::click;
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        for theme in [Theme::default_dark(), Theme::default_light()] {
            let mut bar = StatusBar::new(theme);
            let mut s = with_servers(3);
            s.model = "A gateway model with a very long provider-reported display name".into();
            s.reasoning = Some("high".into());
            bar.update(s);
            for (width, height) in [(80, 24), (120, 40)] {
                let area = RRect::new(0, 0, width, height);
                let mut buf = Buffer::empty(area);
                bar.render(RRect::new(0, height - 1, width, 1), &mut buf);
                let line = bar.build_line(bar.status.as_ref().unwrap());
                assert!(line.width() <= width as usize, "{}", text(&line));
                assert!(text(&line).contains("   ~159.7K (16%)"));
                assert!(text(&line).contains("   ~$0.00   mcp:"));
                let hit = bar.mcp_hit;
                assert!(hit.width > 0);
                assert_eq!(buf[(hit.x, hit.y)].symbol(), "m");
                assert!(!bar.handle_mcp_mouse(click(hit.x - 1, hit.y)));
                assert!(bar.handle_mcp_mouse(click(hit.x, hit.y)));
                assert!(bar.is_mcp_open());
                bar.render_mcp_popup(area, &mut buf);
                assert!(crate::ui::components::rect_contains(
                    area,
                    bar.mcp_panel.right() - 1,
                    bar.mcp_panel.bottom() - 1
                ));
                let shown: String = buf.content().iter().map(|cell| cell.symbol()).collect();
                for expected in [
                    "Enabled MCP servers",
                    "server-0",
                    "no tools available",
                    "server-1",
                    "2 tools",
                    "Esc close",
                ] {
                    assert!(shown.contains(expected), "{shown}");
                }
                assert!(bar.handle_mcp_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)));
                assert!(
                    bar.is_mcp_open(),
                    "ordinary keys are consumed, not sent to the composer"
                );
                assert!(bar.handle_mcp_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
                assert!(!bar.is_mcp_open());
            }
        }
    }

    #[test]
    fn popup_scrolls_all_enabled_servers_and_dismisses_without_click_through() {
        use crate::ui::components::test_util::click;
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut bar = StatusBar::default();
        bar.update(with_servers(25));
        bar.show_mcp();
        let area = RRect::new(0, 0, 80, 24);
        let mut buf = Buffer::empty(area);
        bar.render_mcp_popup(area, &mut buf);
        bar.handle_mcp_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        bar.render_mcp_popup(area, &mut buf);
        let shown: String = buf.content().iter().map(|cell| cell.symbol()).collect();
        assert!(shown.contains("server-24"));
        assert!(!shown.contains("server-0 "));
        assert!(
            bar.handle_mcp_mouse(click(0, 0)),
            "outside click is consumed"
        );
        assert!(!bar.is_mcp_open());

        bar.update(status());
        bar.render(RRect::new(0, 23, 80, 1), &mut buf);
        assert_eq!(bar.mcp_hit, RRect::default());
        bar.show_mcp();
        bar.render_mcp_popup(area, &mut buf);
        let shown: String = buf.content().iter().map(|cell| cell.symbol()).collect();
        assert!(shown.contains("No enabled MCP servers."));
    }

    #[test]
    fn context_estimate_opens_scrollable_breakdown_popup() {
        use crate::ui::components::test_util::click;
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let report = ContextBreakdown {
            context_cap_tokens: 100_000,
            total_tokens: 12_000,
            total_percent_of_cap: 12.0,
            system_prompt: crate::context::TokenShare {
                tokens: 2_000,
                percent_of_cap: 2.0,
            },
            tool_schemas: crate::context::TokenShare {
                tokens: 2_000,
                percent_of_cap: 2.0,
            },
            tool_schemas_native: true,
            tools: (0..20)
                .map(|i| crate::context::ToolSchemaEstimate {
                    name: format!("tool-{i}"),
                    tokens: 100,
                    percent_of_cap: 0.1,
                })
                .collect(),
            project_instructions: vec![crate::context::InstructionEstimate {
                path: "project/long-instruction-file/AGENTS.md".into(),
                tokens: 200,
                percent_of_cap: 0.2,
                omitted_bytes: 8,
            }],
            memory_index: crate::context::TokenShare {
                tokens: 0,
                percent_of_cap: 0.0,
            },
            skills_index: crate::context::TokenShare {
                tokens: 0,
                percent_of_cap: 0.0,
            },
            conversation_history: crate::context::TokenShare {
                tokens: 7_000,
                percent_of_cap: 7.0,
            },
        };
        let snapshot = Arc::new(std::sync::RwLock::new(report));
        let mut bar = StatusBar::default();
        bar.set_context_snapshot(snapshot.clone());
        let mut current_status = status();
        current_status.tier = Some(crate::model::ModelTier::Mid);
        current_status.tier_source = Some(crate::events::ModelTierSource::LearnedProfile);
        bar.update(current_status);
        let area = RRect::new(0, 0, 80, 24);
        let mut buf = Buffer::empty(area);
        bar.render(RRect::new(0, 23, 80, 1), &mut buf);
        let hit = bar.context_hit;
        assert!(hit.width > 0);
        assert!(bar.handle_mcp_mouse(click(hit.x, hit.y)));
        assert!(bar.is_context_open());
        bar.render_context_popup(area, &mut buf);
        let shown: String = buf.content().iter().map(|cell| cell.symbol()).collect();
        assert!(shown.contains("Context breakdown"));
        assert!(shown.contains("Next request:"));
        assert!(shown.contains("System prompt"));
        assert!(shown.contains("Tool schemas (20 tools)"));
        assert!(!shown.contains("Effective model tier"));
        assert!(
            bar.context_lines
                .iter()
                .any(|line| line.contains("8 bytes omitted"))
        );
        assert!(
            bar.context_lines
                .iter()
                .any(|line| line.contains("included above"))
        );
        assert!(
            !bar.context_lines
                .iter()
                .any(|line| line.trim_start().starts_with("Tools ("))
        );

        assert!(bar.handle_mcp_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE)));
        bar.render_context_popup(area, &mut buf);
        let shown: String = buf.content().iter().map(|cell| cell.symbol()).collect();
        assert!(shown.contains("tool-19"));
        assert!(shown.contains("estimates may not add up"));
        assert!(bar.handle_mcp_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(!bar.is_context_open());

        let mut text_report = snapshot.read().unwrap().clone();
        text_report.tool_schemas_native = false;
        bar.show_context(Some(text_report.clone()));
        assert!(
            bar.context_lines
                .iter()
                .any(|line| line == "  Text-tool estimate; included in system prompt.")
        );
        assert!(
            bar.context_lines
                .iter()
                .any(|line| line == "Tool schema details:")
        );
        text_report.tools.clear();
        text_report.tool_schemas.tokens = 0;
        text_report.tool_schemas.percent_of_cap = 0.0;
        bar.show_context(Some(text_report));
        assert!(
            bar.context_lines
                .iter()
                .any(|line| line == "  Text-tool estimate; included in system prompt.")
        );
        assert!(
            bar.context_lines
                .iter()
                .any(|line| line.starts_with("Tool schemas (0 tools):"))
        );
        assert!(
            !bar.context_lines
                .iter()
                .any(|line| line == "Tool schema details:")
        );
        let narrow = RRect::new(0, 0, 40, 24);
        let mut narrow_buf = Buffer::empty(narrow);
        bar.render_context_popup(narrow, &mut narrow_buf);
        assert!(bar.context_total_rows > bar.context_lines.len());
        let mut rendered = String::new();
        for _ in 0..bar.context_total_rows {
            bar.render_context_popup(narrow, &mut narrow_buf);
            rendered.push_str(&crate::ui::components::test_util::buffer_text(&narrow_buf));
            bar.handle_mcp_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        }
        assert!(rendered.contains("AGENTS.md"));
        assert!(rendered.contains("8 bytes omitted"));
        bar.handle_mcp_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        bar.render_context_popup(narrow, &mut narrow_buf);
        assert_eq!(
            bar.context_scroll + bar.context_visible_rows,
            bar.context_total_rows
        );
    }

    #[test]
    fn older_status_events_remain_readable_without_inventing_context_or_server_details() {
        let mut value = serde_json::to_value(with_servers(1)).unwrap();
        value.as_object_mut().unwrap().remove("context");
        value.as_object_mut().unwrap().remove("tier");
        value.as_object_mut().unwrap().remove("tier_source");
        value["mcp"]
            .as_object_mut()
            .unwrap()
            .remove("enabled_servers");
        let old: Status = serde_json::from_value(value).unwrap();
        let mut bar = StatusBar::default();
        assert!(text(&bar.build_line(&old)).contains("context unavailable"));
        bar.update(old);
        bar.show_mcp();
        let area = RRect::new(0, 0, 80, 24);
        let mut buf = Buffer::empty(area);
        bar.render_mcp_popup(area, &mut buf);
        let shown: String = buf.content().iter().map(|cell| cell.symbol()).collect();
        assert!(shown.contains("Server details unavailable."));
    }
}
