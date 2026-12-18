//! One-time interactive introduction per tui-design.md §5.10.

use super::overlay::{self, Tone};
use crate::ui::theme::{SemanticRole, Theme};
use ratatui::{
    buffer::Buffer,
    layout::{Alignment, Rect as RRect},
    style::Modifier,
    text::{Line, Span},
    widgets::{Paragraph, Widget},
};
use std::cell::RefCell;
use std::path::Path;
use std::sync::Arc;
use unicode_width::UnicodeWidthStr;

/// Action returned by the welcome screen when a key is handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WelcomeAction {
    /// Dismiss the welcome screen.
    Dismiss,
    /// Open the configuration modal.
    ConfigureProvider,
}

/// Welcome screen state.
#[derive(Debug)]
pub struct WelcomeScreen {
    theme: Arc<Theme>,
    reduced_motion: bool,
    visible: bool,
    provider_configured: bool,
    model_name: Option<String>,
    version: String,
    /// Clickable regions from the last render: (rect, action).
    hit_regions: RefCell<Vec<(RRect, WelcomeAction)>>,
}

impl WelcomeScreen {
    pub fn new(theme: Arc<Theme>, version: String) -> Self {
        let reduced_motion = theme.reduced_motion.enabled;
        Self {
            theme,
            reduced_motion,
            visible: true,
            provider_configured: false,
            model_name: None,
            version,
            hit_regions: RefCell::new(Vec::new()),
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

    /// Update provider/model configuration status.
    pub fn set_config_status(&mut self, provider_configured: bool, model_name: Option<String>) {
        self.provider_configured = provider_configured;
        self.model_name = model_name;
    }

    /// Skip prompted/resumed launches and remember the introduction across projects.
    pub fn prepare_startup(&mut self, user_dir: &Path, skip: bool) -> std::io::Result<()> {
        if skip {
            self.hide();
            return Ok(());
        }
        std::fs::create_dir_all(user_dir)?;
        match std::fs::File::create_new(user_dir.join("welcome-seen")) {
            Ok(_) => self.show(),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => self.hide(),
            Err(error) => return Err(error),
        }
        Ok(())
    }

    /// Show the welcome screen.
    pub fn show(&mut self) {
        self.visible = true;
    }

    /// Hide the welcome screen.
    pub fn hide(&mut self) {
        self.visible = false;
    }

    /// Check if visible.
    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// Handle keyboard input. Returns an action if a key was handled.
    pub fn handle_key(&mut self, key: crossterm::event::KeyEvent) -> Option<WelcomeAction> {
        if !self.visible || key.kind == crossterm::event::KeyEventKind::Release {
            return None;
        }

        if self.provider_configured {
            self.hide();
            return Some(WelcomeAction::Dismiss);
        }

        use crossterm::event::{KeyCode, KeyModifiers};

        match (key.code, key.modifiers) {
            (KeyCode::Esc, KeyModifiers::NONE) => {
                self.hide();
                Some(WelcomeAction::Dismiss)
            }
            (KeyCode::Enter, KeyModifiers::NONE) => Some(WelcomeAction::ConfigureProvider),
            _ => None,
        }
    }

    /// Handle a mouse event. A left click on a call-to-action triggers it.
    pub fn handle_mouse(&mut self, mouse: crossterm::event::MouseEvent) -> Option<WelcomeAction> {
        use crossterm::event::{MouseButton, MouseEventKind};
        if !self.visible || mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return None;
        }
        let action = self
            .hit_regions
            .borrow()
            .iter()
            .find(|(r, _)| super::rect_contains(*r, mouse.column, mouse.row))
            .map(|(_, a)| *a)?;
        if action == WelcomeAction::Dismiss {
            self.hide();
        }
        Some(action)
    }

    /// Render the welcome screen as a centered modal overlay.
    pub fn render(&self, area: RRect, buf: &mut Buffer) {
        if !self.visible {
            return;
        }

        let accent = self.theme.style(SemanticRole::Accent);
        let muted = self.theme.style(SemanticRole::CanvasMuted);
        let bold = |style: ratatui::style::Style| style.add_modifier(Modifier::BOLD);

        let panel_w = overlay::centered(area, 70, 60, 90, 1).width;
        let inner_w = panel_w.saturating_sub(overlay::chrome_width(&self.theme));
        let two_columns = inner_w >= 2 * GRID_COLUMN;

        let mut lines = vec![
            Line::from(vec![
                Span::styled("≈≈ okeanos", bold(accent)),
                Span::styled(format!("  {}", self.version), muted),
            ]),
            Line::from(""),
        ];
        lines.push(if self.provider_configured {
            let model = self.model_name.as_deref().unwrap_or("unknown").to_string();
            Line::from(vec![
                Span::styled("● Configured", self.theme.style(SemanticRole::Ok)),
                Span::styled(" · ", muted),
                Span::styled(model, self.theme.style(SemanticRole::CanvasFg)),
            ])
        } else {
            Line::from(Span::styled("○ Not configured", muted))
        });
        lines.push(Line::from(""));

        let cell = |(key, desc): (&'static str, &'static str)| {
            [
                Span::styled(format!("{key:<KEY_COLUMN$}"), accent),
                Span::styled(format!("{desc:<DESC_COLUMN$}"), muted),
            ]
        };
        if two_columns {
            let (left, right) = BINDINGS.split_at(BINDINGS.len().div_ceil(2));
            for (row, &binding) in left.iter().enumerate() {
                let mut spans = cell(binding).to_vec();
                if let Some(&right) = right.get(row) {
                    spans.push(Span::raw(" ".repeat(GRID_GAP)));
                    spans.extend(cell(right));
                }
                lines.push(Line::from(spans));
            }
        } else {
            lines.extend(BINDINGS.iter().map(|&b| Line::from(cell(b).to_vec())));
        }
        lines.push(Line::from(""));

        let panel_area = overlay::centered(
            area,
            70,
            60,
            90,
            lines.len() as u16 + 1 + overlay::chrome_height(),
        );
        let inner =
            overlay::modal_frame(buf, panel_area, "Welcome", None, Tone::Normal, &self.theme);

        // Call to action
        let cta_y = inner.y + lines.len() as u16;
        let cta_visible = cta_y < inner.y + inner.height;
        let mut regions = Vec::new();
        let width = |text: &str| UnicodeWidthStr::width(text) as u16;
        if self.provider_configured {
            let text = "Press any key to begin…";
            regions.push((
                RRect::new(inner.x, cta_y, width(text), 1),
                WelcomeAction::Dismiss,
            ));
            lines.push(Line::from(Span::styled(
                text,
                bold(self.theme.style(SemanticRole::Ok)),
            )));
        } else {
            let fg = bold(self.theme.style(SemanticRole::CanvasFg));
            let configure = [("[Enter]", bold(accent)), (" Configure provider", fg)];
            let dismiss = [("[Esc]", bold(accent)), (" Dismiss", muted)];
            let configure_w: u16 = configure.iter().map(|(t, _)| width(t)).sum();
            let dismiss_w: u16 = dismiss.iter().map(|(t, _)| width(t)).sum();
            let gap = "  ·  ";
            regions.push((
                RRect::new(inner.x, cta_y, configure_w, 1),
                WelcomeAction::ConfigureProvider,
            ));
            regions.push((
                RRect::new(inner.x + configure_w + width(gap), cta_y, dismiss_w, 1),
                WelcomeAction::Dismiss,
            ));
            let mut spans: Vec<Span> = configure
                .into_iter()
                .map(|(t, s)| Span::styled(t, s))
                .collect();
            spans.push(Span::styled(gap, muted));
            spans.extend(dismiss.into_iter().map(|(t, s)| Span::styled(t, s)));
            lines.push(Line::from(spans));
        }

        *self.hit_regions.borrow_mut() = if cta_visible { regions } else { Vec::new() };

        Paragraph::new(lines)
            .alignment(Alignment::Left)
            .render(inner, buf);
    }
}

const BINDINGS: [(&str, &str); 11] = [
    ("Ctrl+P", "Command palette"),
    ("Enter", "Send prompt"),
    ("Shift+Enter", "New line"),
    ("Ctrl+C", "Cancel turn / exit"),
    ("Ctrl+Q", "Quit"),
    ("↑/↓", "Scroll conversation"),
    ("PgUp/PgDn", "Page scroll"),
    ("Home/End", "Top / bottom"),
    ("Tab", "Cycle focus"),
    ("f", "Cycle log filter"),
    ("Space", "Toggle todo"),
];
const KEY_COLUMN: usize = 13;
const DESC_COLUMN: usize = 20;
const GRID_GAP: usize = 2;
/// One key-binding cell of the grid, including the gap before a second column.
const GRID_COLUMN: u16 = (KEY_COLUMN + DESC_COLUMN + GRID_GAP) as u16;

impl Default for WelcomeScreen {
    fn default() -> Self {
        Self::new(Theme::default_dark(), env!("CARGO_PKG_VERSION").to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn test_theme() -> Arc<Theme> {
        Theme::default_dark()
    }

    #[test]
    fn test_welcome_screen_new() {
        let screen = WelcomeScreen::new(test_theme(), "0.1.0".to_string());
        assert!(screen.is_visible());
    }

    #[test]
    fn test_show_hide() {
        let mut screen = WelcomeScreen::new(test_theme(), "0.1.0".to_string());
        screen.hide();
        assert!(!screen.is_visible());
        screen.show();
        assert!(screen.is_visible());
    }

    #[test]
    fn test_config_status() {
        let mut screen = WelcomeScreen::new(test_theme(), "0.1.0".to_string());
        screen.set_config_status(true, Some("gpt-4o-mini".to_string()));
        assert!(screen.provider_configured);
        assert_eq!(screen.model_name, Some("gpt-4o-mini".to_string()));
    }

    #[test]
    fn welcome_is_shown_once_across_launches_without_needing_a_provider() {
        let dir = tempfile::tempdir().unwrap();
        let user_dir = dir.path().join("okeanos");
        let mut screen = WelcomeScreen::new(test_theme(), "test".into());
        screen.prepare_startup(&user_dir, false).unwrap();
        assert!(screen.is_visible());

        let mut reopened = WelcomeScreen::new(test_theme(), "test".into());
        reopened.prepare_startup(&user_dir, false).unwrap();
        assert!(!reopened.is_visible());
    }

    #[test]
    fn skipped_launch_does_not_consume_first_welcome() {
        let dir = tempfile::tempdir().unwrap();
        let user_dir = dir.path().join("okeanos");
        let mut screen = WelcomeScreen::new(test_theme(), "test".into());
        screen.prepare_startup(&user_dir, true).unwrap();
        assert!(!screen.is_visible());
        assert!(!user_dir.exists());
        screen.prepare_startup(&user_dir, false).unwrap();
        assert!(screen.is_visible());
    }

    #[test]
    fn unwritable_welcome_marker_reports_error_without_hiding_introduction() {
        let dir = tempfile::tempdir().unwrap();
        let not_directory = dir.path().join("file");
        std::fs::write(&not_directory, "").unwrap();
        let mut screen = WelcomeScreen::new(test_theme(), "test".into());
        assert!(screen.prepare_startup(&not_directory, false).is_err());
        assert!(screen.is_visible());
    }

    #[test]
    fn configured_welcome_dismisses_on_any_key_including_enter() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut screen = WelcomeScreen::new(test_theme(), "test".into());
        screen.set_config_status(true, Some("model".into()));
        for code in [
            KeyCode::Char('a'),
            KeyCode::Enter,
            KeyCode::Up,
            KeyCode::Esc,
        ] {
            screen.show();
            assert_eq!(
                screen.handle_key(KeyEvent::new(code, KeyModifiers::NONE)),
                Some(WelcomeAction::Dismiss)
            );
            assert!(!screen.is_visible());
        }
        assert_eq!(
            screen.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            None
        );
    }

    #[test]
    fn test_handle_key_esc_dismisses() {
        let mut screen = WelcomeScreen::new(test_theme(), "0.1.0".to_string());
        assert!(screen.is_visible());
        let key = crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Esc,
            crossterm::event::KeyModifiers::NONE,
        );
        let action = screen.handle_key(key);
        assert_eq!(action, Some(WelcomeAction::Dismiss));
        assert!(!screen.is_visible());
    }

    #[test]
    fn test_handle_key_enter_opens_config() {
        let mut screen = WelcomeScreen::new(test_theme(), "0.1.0".to_string());
        let key = crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        );
        let action = screen.handle_key(key);
        assert_eq!(action, Some(WelcomeAction::ConfigureProvider));
        // Enter does NOT dismiss; screen stays visible until config modal closes
        assert!(screen.is_visible());
    }

    #[test]
    fn test_handle_key_other_key_ignored() {
        let mut screen = WelcomeScreen::new(test_theme(), "0.1.0".to_string());
        let key = crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('a'),
            crossterm::event::KeyModifiers::NONE,
        );
        let action = screen.handle_key(key);
        assert_eq!(action, None);
        assert!(screen.is_visible());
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
    fn test_mouse_click_actions() {
        let area = RRect::new(0, 0, 100, 40);
        let mut screen = WelcomeScreen::new(test_theme(), "0.1.0".to_string());
        screen.render(area, &mut Buffer::empty(area));
        let regions = screen.hit_regions.borrow().clone();
        assert_eq!(regions.len(), 2);

        let (configure, _) = regions[0];
        assert_eq!(
            screen.handle_mouse(click(configure.x + 1, configure.y)),
            Some(WelcomeAction::ConfigureProvider)
        );
        assert!(screen.is_visible());

        let (dismiss, _) = regions[1];
        assert_eq!(
            screen.handle_mouse(click(dismiss.x + 1, dismiss.y)),
            Some(WelcomeAction::Dismiss)
        );
        assert!(!screen.is_visible());
    }
}
