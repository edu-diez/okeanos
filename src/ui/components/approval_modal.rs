//! Approval/confirm modal — centered, keyboard-first per tui-design.md §5.4.
//!
//! Title "Approve tool call?", tool name + args preview.
//! Three actions: Allow / Deny / Allow always for this session.
//! Keyboard-first: Enter allows, Esc denies, arrow keys move focus.
//! High-contrast focus ring.

use super::diff_view;
use super::overlay::{self, Tone};
use crate::events::{ApprovalDecision, ApprovalRequest, FileDiff};
use crate::ui::theme::{SemanticRole, Theme};
use ratatui::{
    buffer::Buffer,
    layout::{Alignment, Constraint, Direction, Layout, Rect as RRect},
    style::Modifier,
    text::{Line, Span},
    widgets::{Paragraph, Widget},
};
use std::cell::Cell;
use std::sync::Arc;

/// Approval modal state.
#[derive(Debug)]
pub struct ApprovalModal {
    request: Option<ApprovalRequest>,
    theme: Arc<Theme>,
    reduced_motion: bool,
    focused_button: usize, // 0=Allow, 1=Deny, 2=Allow Always
    visible: bool,
    /// Button rects from the last render, for mouse hit-testing.
    button_rects: Cell<[RRect; 3]>,
    /// First visible diff row.
    scroll: Cell<usize>,
    /// Largest useful `scroll` from the last render.
    max_scroll: Cell<usize>,
}

const BUTTON_LABELS: [&str; 3] = ["[ Allow ]", "[ Deny ]", "[ Allow always ]"];
const BUTTON_GAP: u16 = 2;
/// Rows moved by `PgUp`/`PgDn` when the diff area size isn't known yet.
const PAGE_ROWS: usize = 8;

impl ApprovalModal {
    pub fn new(theme: Arc<Theme>) -> Self {
        let reduced_motion = theme.reduced_motion.enabled;
        Self {
            request: None,
            theme,
            reduced_motion,
            focused_button: 0,
            visible: false,
            button_rects: Cell::new([RRect::default(); 3]),
            scroll: Cell::new(0),
            max_scroll: Cell::new(0),
        }
    }

    /// Scroll the diff by `delta` rows (negative is up), clamped to what was last rendered.
    fn scroll_by(&self, delta: isize) {
        let next = self.scroll.get().saturating_add_signed(delta);
        self.scroll.set(next.min(self.max_scroll.get()));
    }

    /// Handle a mouse event. A left click on a button decides; the wheel scrolls the diff;
    /// clicks elsewhere are swallowed so they can't leak to the UI underneath or approve by accident.
    pub fn handle_mouse(
        &mut self,
        mouse: crossterm::event::MouseEvent,
    ) -> Option<ApprovalDecision> {
        use crossterm::event::{MouseButton, MouseEventKind};
        if !self.visible {
            return None;
        }
        match mouse.kind {
            MouseEventKind::ScrollUp => self.scroll_by(-3),
            MouseEventKind::ScrollDown => self.scroll_by(3),
            _ => {}
        }
        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return None;
        }
        let idx = self
            .button_rects
            .get()
            .iter()
            .position(|r| super::rect_contains(*r, mouse.column, mouse.row))?;
        Some(self.decide(idx))
    }

    fn decide(&mut self, button: usize) -> ApprovalDecision {
        let decision = match button {
            0 => ApprovalDecision::Allow,
            2 => ApprovalDecision::AllowAlways,
            _ => ApprovalDecision::Deny,
        };
        self.hide();
        decision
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

    /// Show the approval modal with a request.
    pub fn show(&mut self, request: ApprovalRequest) {
        self.request = Some(request);
        self.visible = true;
        self.focused_button = 0; // Default to Allow
        self.scroll.set(0);
        self.max_scroll.set(0);
    }

    /// Hide the approval modal.
    pub fn hide(&mut self) {
        self.visible = false;
        self.request = None;
    }

    /// Check if modal is visible.
    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// Get the current request.
    pub fn request(&self) -> Option<&ApprovalRequest> {
        self.request.as_ref()
    }

    /// Handle keyboard input.
    /// Returns Some(decision) if a decision was made, None otherwise.
    pub fn handle_key(&mut self, key: crossterm::event::KeyEvent) -> Option<ApprovalDecision> {
        if !self.visible {
            return None;
        }

        use crossterm::event::{KeyCode, KeyModifiers};

        match key.code {
            KeyCode::Enter => Some(self.decide(self.focused_button)),
            KeyCode::Esc => {
                self.hide();
                Some(ApprovalDecision::Deny)
            }
            KeyCode::Up => {
                self.scroll_by(-1);
                None
            }
            KeyCode::Down => {
                self.scroll_by(1);
                None
            }
            KeyCode::PageUp => {
                self.scroll_by(-(PAGE_ROWS as isize));
                None
            }
            KeyCode::PageDown => {
                self.scroll_by(PAGE_ROWS as isize);
                None
            }
            KeyCode::Home => {
                self.scroll.set(0);
                None
            }
            KeyCode::End => {
                self.scroll.set(self.max_scroll.get());
                None
            }
            KeyCode::Tab | KeyCode::Right => {
                self.focused_button = (self.focused_button + 1) % 3;
                None
            }
            KeyCode::BackTab | KeyCode::Left => {
                self.focused_button = (self.focused_button + 2) % 3;
                None
            }
            KeyCode::Char('a') | KeyCode::Char('A')
                if key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                // Ctrl+A = Allow Always
                self.focused_button = 2;
                None
            }
            KeyCode::Char('d') | KeyCode::Char('D')
                if key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                // Ctrl+D = Deny
                self.focused_button = 1;
                None
            }
            _ => None,
        }
    }

    /// Render the modal.
    pub fn render(&self, area: RRect, buf: &mut Buffer) {
        if !self.visible {
            return;
        }

        let request = match &self.request {
            Some(r) => r,
            None => return,
        };

        // Modal dimensions: a diff gets a taller, wider modal so it is readable.
        let diff = request.diff.as_ref();
        let modal_area = if diff.is_some() {
            let h = (u32::from(area.height) * 3 / 4).clamp(12, 32) as u16;
            overlay::centered(area, 90, 50, 110, h)
        } else {
            overlay::centered(area, 80, 50, 80, 12)
        };
        let inner = overlay::modal_frame(
            buf,
            modal_area,
            "Approve tool call?",
            Some("Enter allow · Esc deny · ←/→ choose"),
            Tone::Warn,
            &self.theme,
        );

        // Content layout
        let content_layout = Layout::default()
            .direction(Direction::Vertical)
            .constraints(if diff.is_some() {
                vec![
                    Constraint::Length(1), // Tool name and file summary
                    Constraint::Min(1),    // Diff
                    Constraint::Length(1), // Scroll hint
                    Constraint::Length(1), // Buttons
                ]
            } else {
                vec![
                    Constraint::Length(1), // Tool name
                    Constraint::Length(3), // Args preview
                    Constraint::Min(1),    // Spacer
                    Constraint::Length(1), // Buttons
                ]
            })
            .split(inner);

        // Tool name
        let mut tool_name = vec![
            Span::styled("Tool ", self.theme.style(SemanticRole::CanvasMuted)),
            Span::styled(
                &request.tool,
                self.theme
                    .style(SemanticRole::Tool)
                    .add_modifier(Modifier::BOLD),
            ),
        ];
        if let Some(diff) = diff {
            tool_name.push(Span::raw(" "));
            tool_name.extend(diff_view::summary_spans(&self.theme, diff));
        }
        Paragraph::new(Line::from(tool_name))
            .alignment(Alignment::Left)
            .render(content_layout[0], buf);

        if let Some(diff) = diff {
            self.render_diff(diff, content_layout[1], content_layout[2], buf);
        } else {
            // Args preview (truncated)
            let args_str = serde_json::to_string(&request.args).unwrap_or_default();
            let preview = if args_str.chars().count() > 200 {
                format!("{}...", args_str.chars().take(200).collect::<String>())
            } else {
                args_str
            };

            let args_lines = vec![
                Line::from(vec![Span::styled(
                    "Args",
                    self.theme.style(SemanticRole::CanvasMuted),
                )]),
                Line::from(vec![Span::styled(
                    preview,
                    self.theme.style(SemanticRole::System),
                )]),
            ];
            Paragraph::new(args_lines)
                .alignment(Alignment::Left)
                .render(content_layout[1], buf);
        }
        // Buttons
        let buttons = self.render_buttons();
        let total: u16 = BUTTON_LABELS.iter().map(|l| l.len() as u16).sum::<u16>()
            + BUTTON_GAP * (BUTTON_LABELS.len() as u16 - 1);
        let row = content_layout[3];
        let mut x = row.x + row.width.saturating_sub(total);
        let mut rects = [RRect::default(); 3];
        for (rect, label) in rects.iter_mut().zip(BUTTON_LABELS) {
            let w = label.len() as u16;
            *rect = RRect::new(x, row.y, w, 1).intersection(row);
            x += w + BUTTON_GAP;
        }
        self.button_rects.set(rects);
        Paragraph::new(buttons)
            .alignment(Alignment::Right)
            .render(content_layout[3], buf);
    }

    /// Render the scrollable diff in `area` and its position hint in `hint_row`.
    fn render_diff(&self, diff: &FileDiff, area: RRect, hint_row: RRect, buf: &mut Buffer) {
        let rows = diff_view::render_rows(&self.theme, diff, area.width as usize, "", None).lines;
        let visible = area.height as usize;
        let max_scroll = rows.len().saturating_sub(visible);
        self.max_scroll.set(max_scroll);
        let start = self.scroll.get().min(max_scroll);
        self.scroll.set(start);

        Paragraph::new(
            rows.iter()
                .skip(start)
                .take(visible)
                .cloned()
                .collect::<Vec<_>>(),
        )
        .render(area, buf);

        let hint = if max_scroll == 0 {
            String::new()
        } else {
            format!(
                "↑/↓ PgUp/PgDn scroll · rows {}-{} of {}",
                start + 1,
                (start + visible).min(rows.len()),
                rows.len()
            )
        };
        Paragraph::new(Line::from(Span::styled(
            hint,
            self.theme.style(SemanticRole::CanvasMuted),
        )))
        .render(hint_row, buf);
    }

    /// Render the three actions: the focused one as a solid accent pill, the others as
    /// bracketed text in their semantic color.
    fn render_buttons(&self) -> Line<'_> {
        let roles = [SemanticRole::Ok, SemanticRole::Error, SemanticRole::Warn];
        let gap = " ".repeat(BUTTON_GAP as usize);
        let mut spans = Vec::new();
        for (i, (label, role)) in BUTTON_LABELS.iter().zip(roles).enumerate() {
            if i > 0 {
                spans.push(Span::raw(gap.clone()));
            }
            let style = if i == self.focused_button {
                self.theme
                    .style_bg(SemanticRole::CanvasBg, SemanticRole::Accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                self.theme.style(role)
            };
            spans.push(Span::styled(*label, style));
        }
        Line::from(spans)
    }
}

impl Default for ApprovalModal {
    fn default() -> Self {
        Self::new(Theme::default_dark())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::ApprovalRequest;
    use std::sync::Arc;

    fn test_theme() -> Arc<Theme> {
        Theme::default_dark()
    }

    #[test]
    fn test_approval_modal_new() {
        let modal = ApprovalModal::new(test_theme());
        assert!(!modal.is_visible());
        assert!(modal.request().is_none());
    }

    #[test]
    fn test_show_hide() {
        let mut modal = ApprovalModal::new(test_theme());
        let request = ApprovalRequest {
            id: "test-1".to_string(),
            tool: "write".to_string(),
            args: serde_json::json!({"path": "test.txt", "content": "hello"}),
            diff: None,
        };
        modal.show(request.clone());
        assert!(modal.is_visible());
        assert_eq!(modal.request().unwrap().id, "test-1");
        assert_eq!(modal.focused_button, 0);

        modal.hide();
        assert!(!modal.is_visible());
        assert!(modal.request().is_none());
    }

    #[test]
    fn test_handle_key_enter_allow() {
        let mut modal = ApprovalModal::new(test_theme());
        let request = ApprovalRequest {
            id: "test-1".to_string(),
            tool: "write".to_string(),
            args: serde_json::json!({}),
            diff: None,
        };
        modal.show(request);

        let key = crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        );
        let decision = modal.handle_key(key);
        assert_eq!(decision, Some(ApprovalDecision::Allow));
        assert!(!modal.is_visible());
    }

    #[test]
    fn test_handle_key_esc_deny() {
        let mut modal = ApprovalModal::new(test_theme());
        let request = ApprovalRequest {
            id: "test-1".to_string(),
            tool: "write".to_string(),
            args: serde_json::json!({}),
            diff: None,
        };
        modal.show(request);

        let key = crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Esc,
            crossterm::event::KeyModifiers::NONE,
        );
        let decision = modal.handle_key(key);
        assert_eq!(decision, Some(ApprovalDecision::Deny));
        assert!(!modal.is_visible());
    }

    #[test]
    fn test_handle_key_tab_cycle() {
        let mut modal = ApprovalModal::new(test_theme());
        let request = ApprovalRequest {
            id: "test-1".to_string(),
            tool: "write".to_string(),
            args: serde_json::json!({}),
            diff: None,
        };
        modal.show(request);

        // Tab cycles through buttons
        assert_eq!(modal.focused_button, 0);
        let key = crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Tab,
            crossterm::event::KeyModifiers::NONE,
        );
        modal.handle_key(key);
        assert_eq!(modal.focused_button, 1);
        modal.handle_key(key);
        assert_eq!(modal.focused_button, 2);
        modal.handle_key(key);
        assert_eq!(modal.focused_button, 0);
    }

    #[test]
    fn test_handle_key_shift_tab_cycle_back() {
        let mut modal = ApprovalModal::new(test_theme());
        let request = ApprovalRequest {
            id: "test-1".to_string(),
            tool: "write".to_string(),
            args: serde_json::json!({}),
            diff: None,
        };
        modal.show(request);

        assert_eq!(modal.focused_button, 0);
        let key = crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::BackTab,
            crossterm::event::KeyModifiers::NONE,
        );
        modal.handle_key(key);
        assert_eq!(modal.focused_button, 2);
    }

    #[test]
    fn test_handle_key_allow_always() {
        let mut modal = ApprovalModal::new(test_theme());
        let request = ApprovalRequest {
            id: "test-1".to_string(),
            tool: "write".to_string(),
            args: serde_json::json!({}),
            diff: None,
        };
        modal.show(request);

        // Tab to Allow Always (index 2) and press Enter
        modal.focused_button = 2;
        let key = crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        );
        let decision = modal.handle_key(key);
        assert_eq!(decision, Some(ApprovalDecision::AllowAlways));
    }

    fn click(column: u16, row: u16) -> crossterm::event::MouseEvent {
        crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column,
            row,
            modifiers: crossterm::event::KeyModifiers::NONE,
        }
    }

    #[test]
    fn test_mouse_click_buttons() {
        let area = RRect::new(0, 0, 100, 30);
        for (idx, expected) in [
            (0, ApprovalDecision::Allow),
            (1, ApprovalDecision::Deny),
            (2, ApprovalDecision::AllowAlways),
        ] {
            let mut modal = ApprovalModal::new(test_theme());
            modal.show(ApprovalRequest {
                id: "test-1".to_string(),
                tool: "write".to_string(),
                args: serde_json::json!({}),
                diff: None,
            });
            modal.render(area, &mut Buffer::empty(area));

            let rect = modal.button_rects.get()[idx];
            assert_eq!(
                modal.handle_mouse(click(rect.x + 1, rect.y)),
                Some(expected)
            );
            assert!(!modal.is_visible());
        }
    }

    #[test]
    fn long_multibyte_args_do_not_panic_the_preview() {
        let area = RRect::new(0, 0, 100, 30);
        let mut modal = ApprovalModal::new(test_theme());
        // Byte 200 falls inside a 3-byte character.
        modal.show(ApprovalRequest {
            id: "test-1".to_string(),
            tool: "run".to_string(),
            args: serde_json::json!({ "command": "€".repeat(150) }),
            diff: None,
        });
        modal.render(area, &mut Buffer::empty(area));
    }

    #[test]
    fn test_mouse_click_outside_buttons_does_nothing() {
        let area = RRect::new(0, 0, 100, 30);
        let mut modal = ApprovalModal::new(test_theme());
        modal.show(ApprovalRequest {
            id: "test-1".to_string(),
            tool: "write".to_string(),
            args: serde_json::json!({}),
            diff: None,
        });
        modal.render(area, &mut Buffer::empty(area));

        assert_eq!(modal.handle_mouse(click(0, 0)), None);
        assert!(modal.is_visible());
    }

    mod diffs {
        use super::*;
        use crate::events::ChangeKind;
        use crate::tool::diff::{FileChange, Snapshot};

        fn request(diff: FileDiff) -> ApprovalRequest {
            ApprovalRequest {
                id: "e1".to_string(),
                tool: "edit".to_string(),
                args: serde_json::json!({"path": "src/lib.rs", "content": "RAW-ARGS"}),
                diff: Some(diff),
            }
        }

        fn long_diff() -> FileDiff {
            let new: String = (0..60).map(|i| format!("line {i}\n")).collect();
            FileChange::new("src/lib.rs", Snapshot::Absent, Snapshot::Text(new)).to_diff()
        }

        fn screen(modal: &ApprovalModal, w: u16, h: u16) -> String {
            let area = RRect::new(0, 0, w, h);
            let mut buf = Buffer::empty(area);
            modal.render(area, &mut buf);
            (0..h)
                .map(|y| {
                    (0..w)
                        .map(|x| buf[(x, y)].symbol().to_string())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        }

        fn key(code: crossterm::event::KeyCode) -> crossterm::event::KeyEvent {
            crossterm::event::KeyEvent::new(code, crossterm::event::KeyModifiers::NONE)
        }

        #[test]
        fn diff_replaces_the_argument_preview_at_both_sizes() {
            let diff = FileChange::new(
                "src/lib.rs",
                Snapshot::Text("a\nb\n".into()),
                Snapshot::Text("a\nB\n".into()),
            )
            .to_diff();
            for (w, h) in [(80, 24), (120, 40)] {
                let mut modal = ApprovalModal::new(test_theme());
                modal.show(request(diff.clone()));
                let text = screen(&modal, w, h);
                for expected in ["src/lib.rs +1 −1", " 2 - b", " 2 + B", "Allow"] {
                    assert!(text.contains(expected), "{expected:?} missing:\n{text}");
                }
                assert!(!text.contains("RAW-ARGS"));
            }
        }

        #[test]
        fn preflight_error_is_shown_instead_of_a_blank_diff() {
            let failed = FileChange::failed("src/lib.rs", ChangeKind::Modify, "context mismatch");
            let mut modal = ApprovalModal::new(test_theme());
            modal.show(request(failed.to_diff()));
            let text = screen(&modal, 80, 24);
            assert!(
                text.contains("✗ preview failed: context mismatch"),
                "{text}"
            );
        }

        #[test]
        fn long_diffs_scroll_by_key_and_wheel() {
            let mut modal = ApprovalModal::new(test_theme());
            modal.show(request(long_diff()));
            let text = screen(&modal, 80, 24);
            assert!(text.contains("line 0") && !text.contains("line 59"));
            assert!(text.contains("PgUp/PgDn scroll"));

            modal.handle_key(key(crossterm::event::KeyCode::End));
            let text = screen(&modal, 80, 24);
            assert!(text.contains("line 59") && !text.contains("line 0\n"));

            modal.handle_key(key(crossterm::event::KeyCode::Home));
            modal.handle_key(key(crossterm::event::KeyCode::Down));
            let text = screen(&modal, 80, 24);
            assert!(
                !text.contains("@@ -0,0"),
                "scrolled past the hunk header:\n{text}"
            );

            modal.handle_mouse(crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::ScrollDown,
                column: 5,
                row: 5,
                modifiers: crossterm::event::KeyModifiers::NONE,
            });
            assert!(modal.scroll.get() >= 4);
            assert!(modal.is_visible(), "scrolling never decides");
        }

        #[test]
        fn buttons_still_work_with_a_diff() {
            let mut modal = ApprovalModal::new(test_theme());
            modal.show(request(long_diff()));
            screen(&modal, 80, 24);
            let rect = modal.button_rects.get()[1];
            assert_eq!(
                modal.handle_mouse(super::click(rect.x + 1, rect.y)),
                Some(ApprovalDecision::Deny)
            );
        }
    }
}
