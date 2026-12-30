//! Command palette component — centered overlay per tui-design.md §5.7.
//!
//! Lists built-in commands and hosts the session permission-mode picker.

use super::overlay::{self, Tone};
use crate::harness::PermissionMode;
use crate::ui::theme::{SemanticRole, Theme};
use ratatui::{
    buffer::Buffer,
    layout::{Alignment, Rect as RRect},
    style::Modifier,
    text::{Line, Span},
    widgets::{List, ListItem, ListState, Paragraph, Widget},
};
use std::cell::Cell;
use std::sync::Arc;
use unicode_width::UnicodeWidthStr;

/// Command rows shown before the list scrolls.
const MAX_LIST_ROWS: usize = 11;

/// Command palette action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandAction {
    Help,
    Undo,
    Redo,
    Permissions,
    SetPermissionMode(PermissionMode),
    Sidebar,
    Todos,
    Logs,
    Compact,
    Context,
    Mcp,
    Rotate,
    Provider,
    Model,
    Thinking,
    Tier,
    Sessions,
    Tabs,
    Agents,
}

impl CommandAction {
    /// Get the command string for this action.
    pub fn command(&self) -> &str {
        match self {
            CommandAction::Help => "/help",
            CommandAction::Undo => "/undo",
            CommandAction::Redo => "/redo",
            CommandAction::Permissions => "/permissions",
            CommandAction::SetPermissionMode(mode) => mode.as_str(),
            CommandAction::Sidebar => "/sidebar",
            CommandAction::Todos => "/todos",
            CommandAction::Logs => "/logs",
            CommandAction::Compact => "/compact",
            CommandAction::Context => "/context",
            CommandAction::Mcp => "/mcp",
            CommandAction::Rotate => "/rotate",
            CommandAction::Provider => "/provider",
            CommandAction::Model => "/model",
            CommandAction::Thinking => "/thinking",
            CommandAction::Tier => "/tier",
            CommandAction::Sessions => "/sessions",
            CommandAction::Tabs => "/tabs",
            CommandAction::Agents => "/agents",
        }
    }

    /// Get the description for this action.
    pub fn description(&self) -> &str {
        match self {
            CommandAction::Help => "Show help",
            CommandAction::Undo => "Undo last action",
            CommandAction::Redo => "Redo last undone action",
            CommandAction::Permissions => "Choose this session's permission mode",
            CommandAction::SetPermissionMode(mode) => match mode {
                PermissionMode::Default => "Ask before privileged tools",
                PermissionMode::AcceptEdits => "Auto-approve file writes",
                PermissionMode::Plan => "Read-only; honor process/network allow rules",
                PermissionMode::Yolo => "Auto-approve except for ask/deny rules",
            },
            CommandAction::Sidebar => "Show or hide the sidebar",
            CommandAction::Todos => "Show/hide todo panel",
            CommandAction::Logs => "Show/hide log panel",
            CommandAction::Compact => "Compact context (summarize history)",
            CommandAction::Context => "Show context usage breakdown",
            CommandAction::Mcp => "Show enabled MCP servers and available tools",
            CommandAction::Rotate => "Rotate session log (start new segment)",
            CommandAction::Provider => "Add or change a provider (setup)",
            CommandAction::Model => "Switch to another model of your providers",
            CommandAction::Thinking => "Set this session's reasoning level",
            CommandAction::Tier => "Set model tier (small/mid/frontier)",
            CommandAction::Sessions => "Restore an earlier session of this project",
            CommandAction::Tabs => "Switch between live sessions",
            CommandAction::Agents => "Read sub-agent reports",
        }
    }

    /// Parse a typed `/command` (`/config` is accepted as an alias of `/provider`).
    pub fn parse(input: &str) -> Option<CommandAction> {
        let name = input.trim().strip_prefix('/')?.to_lowercase();
        if name == "config" {
            return Some(CommandAction::Provider);
        }
        let typed = format!("/{name}");
        Self::all(true).into_iter().find(|a| a.command() == typed)
    }

    /// Get all built-in commands.
    pub fn all(snapshots_enabled: bool) -> Vec<CommandAction> {
        let mut commands = vec![
            CommandAction::Help,
            CommandAction::Permissions,
            CommandAction::Sidebar,
            CommandAction::Todos,
            CommandAction::Logs,
            CommandAction::Compact,
            CommandAction::Context,
            CommandAction::Mcp,
            CommandAction::Rotate,
            CommandAction::Provider,
            CommandAction::Model,
            CommandAction::Thinking,
            CommandAction::Tier,
            CommandAction::Sessions,
            CommandAction::Tabs,
            CommandAction::Agents,
        ];
        if snapshots_enabled {
            commands.insert(1, CommandAction::Undo);
            commands.insert(2, CommandAction::Redo);
        }
        commands
    }
}

/// Command palette state.
pub struct CommandPalette {
    query: String,
    filtered: Vec<CommandAction>,
    list_state: ListState,
    theme: Arc<Theme>,
    reduced_motion: bool,
    visible: bool,
    current_permission: Option<PermissionMode>,
    on_execute: Option<Box<dyn FnMut(CommandAction) + Send + Sync>>,
    /// Palette panel and list rects/offset from the last render, for mouse hit-testing.
    panel_area: Cell<RRect>,
    list_area: Cell<RRect>,
    list_offset: Cell<usize>,
    snapshots_enabled: bool,
}

impl CommandPalette {
    pub fn new(theme: Arc<Theme>, snapshots_enabled: bool) -> Self {
        let all = CommandAction::all(snapshots_enabled);
        let reduced_motion = theme.reduced_motion.enabled;
        Self {
            query: String::new(),
            filtered: all.clone(),
            list_state: ListState::default(),
            theme,
            reduced_motion,
            visible: false,
            current_permission: None,
            on_execute: None,
            panel_area: Cell::new(RRect::default()),
            list_area: Cell::new(RRect::default()),
            list_offset: Cell::new(0),
            snapshots_enabled,
        }
    }

    /// Handle a mouse event: click runs the clicked command, click outside closes,
    /// wheel moves the selection.
    pub fn handle_mouse(&mut self, mouse: crossterm::event::MouseEvent) -> bool {
        use crossterm::event::{MouseButton, MouseEventKind};
        if !self.visible {
            return false;
        }
        match mouse.kind {
            MouseEventKind::ScrollUp => self.select_prev(),
            MouseEventKind::ScrollDown => self.select_next(),
            MouseEventKind::Down(MouseButton::Left) => {
                let list = self.list_area.get();
                if super::rect_contains(list, mouse.column, mouse.row) {
                    let idx = self.list_offset.get() + (mouse.row - list.y) as usize;
                    if idx < self.filtered.len() {
                        self.list_state.select(Some(idx));
                        self.execute_selected();
                    }
                } else if !super::rect_contains(self.panel_area.get(), mouse.column, mouse.row) {
                    self.hide();
                }
            }
            _ => {}
        }
        true
    }

    fn execute_selected(&mut self) {
        if let Some(selected) = self.list_state.selected()
            && let Some(action) = self.filtered.get(selected).cloned()
        {
            if let Some(mut callback) = self.on_execute.take() {
                callback(action);
                self.on_execute = Some(callback);
            }
            self.hide();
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

    /// Set callback for command execution.
    pub fn on_execute<F>(&mut self, f: F)
    where
        F: FnMut(CommandAction) + Send + Sync + 'static,
    {
        self.on_execute = Some(Box::new(f));
    }

    /// Show the command palette.
    pub fn show(&mut self) {
        self.visible = true;
        self.current_permission = None;
        self.query.clear();
        self.filtered = CommandAction::all(self.snapshots_enabled);
        self.list_state.select(Some(0));
    }

    /// Show the permission modes with the active mode selected.
    pub fn show_permissions(&mut self, current: PermissionMode) {
        self.visible = true;
        self.current_permission = Some(current);
        self.query.clear();
        self.filtered = [
            PermissionMode::Default,
            PermissionMode::AcceptEdits,
            PermissionMode::Plan,
            PermissionMode::Yolo,
        ]
        .map(CommandAction::SetPermissionMode)
        .to_vec();
        self.list_state.select(
            self.filtered
                .iter()
                .position(|action| *action == CommandAction::SetPermissionMode(current)),
        );
        self.panel_area.set(RRect::default());
        self.list_area.set(RRect::default());
    }

    pub fn is_selecting_permissions(&self) -> bool {
        self.current_permission.is_some()
    }

    /// Hide the command palette.
    pub fn hide(&mut self) {
        self.visible = false;
        self.current_permission = None;
        self.query.clear();
        self.filtered = CommandAction::all(self.snapshots_enabled);
        self.list_state.select(None);
    }

    /// Toggle visibility.
    pub fn toggle(&mut self) {
        if self.visible {
            self.hide();
        } else {
            self.show();
        }
    }

    /// Check if visible.
    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// Handle keyboard input.
    pub fn handle_key(&mut self, key: crossterm::event::KeyEvent) -> bool {
        if !self.visible {
            return false;
        }

        use crossterm::event::{KeyCode, KeyModifiers};

        match key.code {
            KeyCode::Char('c')
                if self.is_selecting_permissions()
                    && key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                self.hide();
                true
            }
            KeyCode::Esc => {
                self.hide();
                true
            }
            KeyCode::Enter => {
                self.execute_selected();
                true
            }
            KeyCode::Tab | KeyCode::Down => {
                self.select_next();
                true
            }
            KeyCode::BackTab | KeyCode::Up => {
                self.select_prev();
                true
            }
            _ if self.is_selecting_permissions() => true,
            KeyCode::Char(c) => {
                self.query.push(c);
                self.filter();
                true
            }
            KeyCode::Backspace => {
                self.query.pop();
                self.filter();
                true
            }
            KeyCode::Delete => {
                // Ctrl+Delete: clear query
                if key.modifiers.contains(KeyModifiers::CONTROL) {
                    self.query.clear();
                    self.filter();
                }
                true
            }
            _ => false,
        }
    }

    /// Select next item.
    fn select_next(&mut self) {
        if self.filtered.is_empty() {
            return;
        }
        let i = self.list_state.selected().unwrap_or(0);
        if i + 1 < self.filtered.len() {
            self.list_state.select(Some(i + 1));
        }
    }

    /// Select previous item.
    fn select_prev(&mut self) {
        if self.filtered.is_empty() {
            return;
        }
        let i = self.list_state.selected().unwrap_or(0);
        if i > 0 {
            self.list_state.select(Some(i - 1));
        }
    }

    /// Filter commands based on query.
    fn filter(&mut self) {
        let query = self.query.to_lowercase();
        if query.is_empty() {
            self.filtered = CommandAction::all(self.snapshots_enabled);
        } else {
            self.filtered = CommandAction::all(self.snapshots_enabled)
                .into_iter()
                .filter(|a| {
                    let cmd = a.command().to_lowercase();
                    let desc = a.description().to_lowercase();
                    cmd.contains(&query) || desc.contains(&query)
                })
                .collect();
        }
        self.list_state.select(if self.filtered.is_empty() {
            None
        } else {
            Some(0)
        });
    }

    /// Get current query.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Render the command palette.
    pub fn render(&self, area: RRect, buf: &mut Buffer) {
        if !self.visible {
            return;
        }

        let picking_permissions = self.is_selecting_permissions();
        // The query row and a blank row sit above the command list; the permission list
        // has neither.
        let header_rows = if picking_permissions { 0 } else { 2 };
        let list_rows = if picking_permissions {
            self.filtered.len()
        } else {
            self.filtered.len().clamp(1, MAX_LIST_ROWS)
        } as u16;
        let palette_area = overlay::centered(
            area,
            80,
            50,
            80,
            list_rows + header_rows + overlay::chrome_height(),
        );
        let (title, hint) = if picking_permissions {
            ("Permission mode", "↑/↓ choose · Enter set · Esc cancel")
        } else {
            ("Commands", "↑/↓ choose · Enter run · Esc close")
        };
        let inner = overlay::modal_frame(
            buf,
            palette_area,
            title,
            Some(hint),
            Tone::Normal,
            &self.theme,
        );
        self.panel_area.set(palette_area);

        let list_area = RRect::new(
            inner.x,
            inner.y + header_rows.min(inner.height),
            inner.width,
            inner.height.saturating_sub(header_rows),
        );
        if !picking_permissions {
            let query_line = Line::from(vec![
                Span::styled("› ", self.theme.style(SemanticRole::Accent)),
                Span::styled(&self.query, self.theme.style(SemanticRole::CanvasFg)),
                if self.query.is_empty() {
                    Span::styled(
                        "Type to filter commands",
                        self.theme.style(SemanticRole::CanvasMuted),
                    )
                } else {
                    Span::raw("")
                },
            ]);
            Paragraph::new(query_line)
                .alignment(Alignment::Left)
                .render(RRect::new(inner.x, inner.y, inner.width, 1), buf);
        }

        // Command list
        if !self.filtered.is_empty() {
            let width = list_area.width as usize;
            let name_column = self
                .filtered
                .iter()
                .map(|action| self.command_label(action).width())
                .max()
                .unwrap_or(0)
                .min(width / 2);
            let items: Vec<ListItem> = self
                .filtered
                .iter()
                .enumerate()
                .map(|(idx, action)| {
                    let is_selected = self.list_state.selected() == Some(idx);
                    self.render_command_item(action, is_selected, width, name_column)
                })
                .collect();

            let list = List::new(items);
            let mut state = self.list_state;
            ratatui::widgets::StatefulWidget::render(list, list_area, buf, &mut state);
            self.list_area.set(list_area);
            self.list_offset.set(state.offset());
        } else {
            self.list_area.set(RRect::default());
            // No matches
            let line = Line::from(vec![
                Span::styled(
                    "No commands match '",
                    self.theme.style(SemanticRole::CanvasMuted),
                ),
                Span::styled(&self.query, self.theme.style(SemanticRole::Warn)),
                Span::styled("'", self.theme.style(SemanticRole::CanvasMuted)),
            ]);
            Paragraph::new(line)
                .alignment(Alignment::Left)
                .render(list_area, buf);
        }
    }

    /// The command name, marked `(current)` for the active permission mode.
    fn command_label(&self, action: &CommandAction) -> String {
        let current = self
            .current_permission
            .is_some_and(|mode| *action == CommandAction::SetPermissionMode(mode));
        if current {
            format!("{} (current)", action.command())
        } else {
            action.command().to_string()
        }
    }

    /// Render a single command item, its description starting at `name_column` + 2.
    fn render_command_item(
        &self,
        action: &CommandAction,
        is_selected: bool,
        width: usize,
        name_column: usize,
    ) -> ListItem<'_> {
        let cmd = action.command().to_string();
        let gap = 2 + name_column.saturating_sub(self.command_label(action).width());
        let current = self
            .current_permission
            .is_some_and(|mode| *action == CommandAction::SetPermissionMode(mode));
        let current_text = if current { " (current)" } else { "" };
        // The description gets what is left after the marker, name, tag and gap.
        let used = overlay::MARKER.width() + cmd.width() + current_text.width() + gap;
        let desc = super::ellipsize(action.description(), width.saturating_sub(used));

        let cmd_style = if *action == CommandAction::SetPermissionMode(PermissionMode::Yolo) {
            self.theme.style(SemanticRole::Error)
        } else if is_selected {
            self.theme
                .style(SemanticRole::CanvasFg)
                .add_modifier(Modifier::BOLD)
        } else {
            self.theme.style(SemanticRole::CanvasFg)
        };
        let desc_style = self.theme.style(SemanticRole::CanvasMuted);
        let line = overlay::selected_row(
            vec![
                Span::styled(cmd, cmd_style),
                Span::styled(current_text, desc_style),
                Span::raw(" ".repeat(gap)),
                Span::styled(desc, desc_style),
            ],
            width,
            is_selected,
            &self.theme,
        );

        ListItem::new(line)
    }
}

impl Default for CommandPalette {
    fn default() -> Self {
        Self::new(Theme::default_dark(), true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::sync::Arc;

    fn test_theme() -> Arc<Theme> {
        Theme::default_dark()
    }

    #[test]
    fn long_descriptions_end_with_an_ellipsis_inside_their_row() {
        let mut palette = CommandPalette::new(test_theme(), true);
        palette.show();
        for width in [40u16, 60, 80] {
            let area = RRect::new(0, 0, width, 24);
            let mut buffer = Buffer::empty(area);
            palette.render(area, &mut buffer);
            let text = crate::ui::components::test_util::buffer_text(&buffer);
            let row = text
                .lines()
                .find(|line| line.contains("/mcp"))
                .unwrap_or_else(|| panic!("no /mcp row at {width}:\n{text}"));
            // Either the whole description fits, or it is cut with `…` (never clipped).
            let description = CommandAction::Mcp.description();
            assert!(
                row.contains(description) || row.contains('…'),
                "{width}: {row}"
            );
        }
    }

    #[test]
    fn test_command_palette_new() {
        let palette = CommandPalette::new(test_theme(), true);
        assert!(!palette.is_visible());
        assert_eq!(palette.query(), "");
    }

    #[test]
    fn permissions_replaces_approval_shortcuts_in_palette_and_composer() {
        let mut palette = CommandPalette::new(test_theme(), true);
        palette.show();
        for command in ["/permissions", "/approve", "/deny"] {
            let expected = (command == "/permissions").then_some(CommandAction::Permissions);
            assert_eq!(CommandAction::parse(command), expected);
            palette.query = command.into();
            palette.filter();
            assert_eq!(palette.filtered.first(), expected.as_ref());
        }
    }

    #[test]
    fn permission_picker_starts_at_current_mode_and_only_commits_on_confirmation() {
        let mut palette = CommandPalette::new(test_theme(), true);
        let (tx, rx) = std::sync::mpsc::channel();
        palette.on_execute(move |action| tx.send(action).unwrap());
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);

        // Opening from the palette dispatches a request to show the modes, not a mode change.
        palette.show();
        for ch in "permissions".chars() {
            palette.handle_key(key(KeyCode::Char(ch)));
        }
        palette.handle_key(key(KeyCode::Enter));
        assert_eq!(rx.try_recv().unwrap(), CommandAction::Permissions);

        palette.show_permissions(PermissionMode::Plan);
        palette.handle_key(key(KeyCode::Down));
        assert!(rx.try_recv().is_err());
        palette.handle_key(key(KeyCode::Esc));
        assert!(!palette.is_visible());
        assert!(rx.try_recv().is_err());

        palette.show_permissions(PermissionMode::Plan);
        palette.handle_key(key(KeyCode::Down));
        palette.handle_key(key(KeyCode::Enter));
        assert_eq!(
            rx.try_recv().unwrap(),
            CommandAction::SetPermissionMode(PermissionMode::Yolo)
        );
        assert!(!palette.is_visible());
    }

    #[test]
    fn permission_picker_marks_current_mode_and_accepts_mouse_selection() {
        let mut palette = CommandPalette::new(test_theme(), true);
        let (tx, rx) = std::sync::mpsc::channel();
        palette.on_execute(move |action| tx.send(action).unwrap());
        for (width, height) in [(80, 24), (120, 40)] {
            palette.show_permissions(PermissionMode::Yolo);
            let area = RRect::new(0, 0, width, height);
            let mut buffer = Buffer::empty(area);
            palette.render(area, &mut buffer);
            let output: String = buffer.content().iter().map(|cell| cell.symbol()).collect();
            // Descriptions line up after the longest label, `yolo (current)`.
            assert!(output.contains("default         Ask before privileged tools"));
            assert!(output.contains("accept-edits    Auto-approve file writes"));
            assert!(output.contains("plan            Read-only"));
            assert!(output.contains("yolo (current)  Auto-approve except for ask/deny rules"));

            let list = palette.list_area.get();
            palette.handle_mouse(click(list.x + 2, list.y));
            assert_eq!(
                rx.try_recv().unwrap(),
                CommandAction::SetPermissionMode(PermissionMode::Default)
            );
            assert!(!palette.is_visible());
        }
    }

    #[test]
    fn sessions_is_a_parseable_palette_and_composer_command() {
        assert_eq!(
            CommandAction::parse("/sessions"),
            Some(CommandAction::Sessions)
        );
        assert_eq!(CommandAction::Sessions.command(), "/sessions");
        assert!(CommandAction::all(true).contains(&CommandAction::Sessions));
        assert!(!CommandAction::Sessions.description().is_empty());
    }

    #[test]
    fn thinking_is_a_parseable_palette_and_composer_command() {
        assert_eq!(
            CommandAction::parse("/thinking"),
            Some(CommandAction::Thinking)
        );
        assert_eq!(CommandAction::Thinking.command(), "/thinking");
    }

    #[test]
    fn sidebar_command_is_available_from_palette_and_composer() {
        assert_eq!(
            CommandAction::parse("/sidebar"),
            Some(CommandAction::Sidebar)
        );
        assert_eq!(CommandAction::Sidebar.command(), "/sidebar");
    }

    #[test]
    fn test_show_hide() {
        let mut palette = CommandPalette::new(test_theme(), true);
        palette.show();
        assert!(palette.is_visible());
        assert_eq!(palette.list_state.selected(), Some(0));

        palette.hide();
        assert!(!palette.is_visible());
        assert_eq!(palette.query(), "");
    }

    #[test]
    fn test_toggle() {
        let mut palette = CommandPalette::new(test_theme(), true);
        palette.toggle();
        assert!(palette.is_visible());
        palette.toggle();
        assert!(!palette.is_visible());
    }

    #[test]
    fn test_filter() {
        let mut palette = CommandPalette::new(test_theme(), true);
        palette.show();

        // Type "/un" should match /undo
        palette.query.push_str("/un");
        palette.filter();
        assert_eq!(palette.filtered.len(), 1);
        assert_eq!(palette.filtered[0], CommandAction::Undo);

        // Type "/to" should match /todos, not /thinking
        palette.query.clear();
        palette.query.push_str("/to");
        palette.filter();
        assert_eq!(palette.filtered.len(), 1);
        assert_eq!(palette.filtered[0], CommandAction::Todos);

        // Type "help" should match /help
        palette.query.clear();
        palette.query.push_str("help");
        palette.filter();
        assert_eq!(palette.filtered.len(), 1);
        assert_eq!(palette.filtered[0], CommandAction::Help);
    }

    #[test]
    fn test_key_navigation() {
        let mut palette = CommandPalette::new(test_theme(), true);
        palette.show();

        // Down arrow selects next
        let key = crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Down,
            crossterm::event::KeyModifiers::NONE,
        );
        palette.handle_key(key);
        assert_eq!(palette.list_state.selected(), Some(1));

        // Up arrow selects previous
        let key = crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Up,
            crossterm::event::KeyModifiers::NONE,
        );
        palette.handle_key(key);
        assert_eq!(palette.list_state.selected(), Some(0));
    }

    #[test]
    fn test_command_action() {
        assert_eq!(CommandAction::Help.command(), "/help");
        assert_eq!(CommandAction::Undo.command(), "/undo");
        assert_eq!(CommandAction::Redo.command(), "/redo");
        assert_eq!(CommandAction::Todos.command(), "/todos");
        assert_eq!(CommandAction::Logs.command(), "/logs");
        assert_eq!(CommandAction::Compact.command(), "/compact");
        assert_eq!(CommandAction::Context.command(), "/context");
        assert_eq!(CommandAction::Rotate.command(), "/rotate");
        assert_eq!(
            CommandAction::parse("/context"),
            Some(CommandAction::Context)
        );

        assert_eq!(CommandAction::Help.description(), "Show help");
        assert_eq!(CommandAction::Undo.description(), "Undo last action");
        assert_eq!(
            CommandAction::Compact.description(),
            "Compact context (summarize history)"
        );
        assert_eq!(
            CommandAction::Rotate.description(),
            "Rotate session log (start new segment)"
        );
    }

    #[test]
    fn test_on_execute_callback() {
        let mut palette = CommandPalette::new(test_theme(), true);
        let executed = std::sync::Arc::new(std::sync::Mutex::new(None));
        let executed_clone = executed.clone();
        palette.on_execute(move |action| {
            *executed_clone.lock().unwrap() = Some(action);
        });
        palette.show();

        // Select first item and press Enter
        let key = crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        );
        palette.handle_key(key);

        assert_eq!(*executed.lock().unwrap(), Some(CommandAction::Help));
        assert!(!palette.is_visible());
    }

    fn click(column: u16, row: u16) -> crossterm::event::MouseEvent {
        crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column,
            row,
            modifiers: crossterm::event::KeyModifiers::NONE,
        }
    }

    fn rendered_palette() -> CommandPalette {
        let mut palette = CommandPalette::new(test_theme(), true);
        palette.show();
        let area = RRect::new(0, 0, 100, 30);
        palette.render(area, &mut Buffer::empty(area));
        palette
    }

    #[test]
    fn test_mouse_click_runs_clicked_command() {
        let mut palette = rendered_palette();
        let executed = std::sync::Arc::new(std::sync::Mutex::new(None));
        let executed_clone = executed.clone();
        palette.on_execute(move |action| *executed_clone.lock().unwrap() = Some(action));

        let list = palette.list_area.get();
        palette.handle_mouse(click(list.x + 2, list.y + 2));

        assert_eq!(*executed.lock().unwrap(), Some(CommandAction::Redo));
        assert!(!palette.is_visible());
    }

    #[test]
    fn test_mouse_click_outside_closes_and_wheel_selects() {
        let mut palette = rendered_palette();
        let wheel = |kind| crossterm::event::MouseEvent {
            kind,
            column: 0,
            row: 0,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        palette.handle_mouse(wheel(crossterm::event::MouseEventKind::ScrollDown));
        assert_eq!(palette.list_state.selected(), Some(1));
        palette.handle_mouse(wheel(crossterm::event::MouseEventKind::ScrollUp));
        assert_eq!(palette.list_state.selected(), Some(0));

        palette.handle_mouse(click(0, 0));
        assert!(!palette.is_visible());
    }
}
