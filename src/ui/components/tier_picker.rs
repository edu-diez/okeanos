//! Model tier picker overlay for `/tier`: set the model tier (small/mid/frontier) for the
//! current model. This persists to the config file.

use super::rect_contains;
use crate::model::ModelTier;
use crate::ui::theme::{SemanticRole, Theme};
use ratatui::{
    buffer::Buffer,
    layout::{Alignment, Rect as RRect},
    style::Modifier,
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Widget},
};
use std::cell::Cell;
use std::sync::Arc;

#[derive(Debug)]
pub struct TierPicker {
    theme: Arc<Theme>,
    visible: bool,
    model: String,
    tiers: Vec<Option<ModelTier>>,
    current: Option<ModelTier>,
    /// Set by [`TierPicker::offer`]: the tier the harness guessed for a model it cannot rank.
    suggested: Option<ModelTier>,
    selected: usize,
    first_visible: usize,
    /// `None` = no selection / cancelled; `Some(None)` = auto; `Some(Some(tier))` = explicit tier.
    result: Option<Option<ModelTier>>,
    panel: Cell<RRect>,
    rows: Cell<(u16, usize, usize)>,
}

impl TierPicker {
    pub fn new(theme: Arc<Theme>) -> Self {
        Self {
            theme,
            visible: false,
            model: String::new(),
            tiers: Vec::new(),
            current: None,
            suggested: None,
            selected: 0,
            first_visible: 0,
            result: None,
            panel: Cell::new(RRect::default()),
            rows: Cell::new((0, 0, 0)),
        }
    }

    pub fn set_theme(&mut self, theme: Arc<Theme>) {
        self.theme = theme;
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub fn show(&mut self, model: &str, current: Option<ModelTier>) {
        self.model = model.to_string();
        // None represents "auto" (detect from capabilities)
        self.tiers = vec![
            None,
            Some(ModelTier::Small),
            Some(ModelTier::Mid),
            Some(ModelTier::Frontier),
        ];
        self.current = current;
        self.suggested = None;
        self.selected = self
            .tiers
            .iter()
            .position(|tier| *tier == current)
            .unwrap_or(0);
        self.first_visible = 0;
        self.result = None;
        self.visible = true;
    }

    /// Open the picker for a model whose tier the harness can only guess. Nothing is saved
    /// yet, so no tier is current; `suggested` is highlighted and the user confirms or
    /// changes it. Esc keeps the guess.
    pub fn offer(&mut self, model: &str, suggested: ModelTier) {
        self.show(model, None);
        self.suggested = Some(suggested);
        self.selected = self
            .tiers
            .iter()
            .position(|tier| *tier == Some(suggested))
            .unwrap_or(0);
    }

    pub fn hide(&mut self) {
        self.visible = false;
    }

    pub fn take_selection(&mut self) -> Option<Option<ModelTier>> {
        self.result.take()
    }

    fn move_selection(&mut self, amount: isize) {
        if self.tiers.is_empty() {
            return;
        }
        self.selected =
            (self.selected as isize + amount).clamp(0, self.tiers.len() as isize - 1) as usize;
        let (_, visible_start, visible_count) = self.rows.get();
        if visible_count > 0 {
            if self.selected < visible_start {
                self.first_visible = self.selected;
            } else if self.selected >= visible_start + visible_count {
                self.first_visible = self.selected + 1 - visible_count;
            }
        }
    }

    fn accept(&mut self) {
        if let Some(tier) = self.tiers.get(self.selected) {
            self.result = Some(*tier);
            self.hide();
        }
    }

    pub fn handle_key(&mut self, key: crossterm::event::KeyEvent) -> bool {
        use crossterm::event::{KeyCode, KeyModifiers};
        match key.code {
            KeyCode::Esc => {
                self.hide();
                true
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.hide();
                true
            }
            KeyCode::Up => {
                self.move_selection(-1);
                true
            }
            KeyCode::Down => {
                self.move_selection(1);
                true
            }
            KeyCode::Home => {
                if !self.tiers.is_empty() {
                    self.selected = 0;
                    self.first_visible = 0;
                }
                true
            }
            KeyCode::End => {
                if !self.tiers.is_empty() {
                    self.move_selection(self.tiers.len() as isize);
                }
                true
            }
            KeyCode::Enter => {
                self.accept();
                true
            }
            KeyCode::Char('j') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.move_selection(1);
                true
            }
            KeyCode::Char('k') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.move_selection(-1);
                true
            }
            _ => false,
        }
    }

    pub fn handle_mouse(&mut self, mouse: crossterm::event::MouseEvent) {
        use crossterm::event::MouseEventKind;
        let panel = self.panel.get();
        if !rect_contains(panel, mouse.column, mouse.row) {
            if matches!(mouse.kind, MouseEventKind::Down(_)) {
                self.hide();
            }
            return;
        }
        let inner = panel.inner(ratatui::layout::Margin::new(1, 1));
        match mouse.kind {
            MouseEventKind::Down(crossterm::event::MouseButton::Left) => {
                if mouse.row >= inner.y && mouse.row < inner.y + inner.height {
                    let idx = self.first_visible + (mouse.row - inner.y) as usize;
                    if idx < self.tiers.len() {
                        self.selected = idx;
                        self.accept();
                    }
                }
            }
            MouseEventKind::ScrollUp => {
                self.move_selection(-1);
            }
            MouseEventKind::ScrollDown => {
                self.move_selection(1);
            }
            _ => {}
        }
    }

    pub fn render(&self, area: RRect, buf: &mut Buffer) {
        if !self.visible {
            return;
        }
        let width = area.width.min(54);
        let height = (self.tiers.len().clamp(1, 10) as u16 + 4).min(area.height.saturating_sub(1));
        let panel = RRect::new(
            area.x + (area.width.saturating_sub(width)) / 2,
            area.y + (area.height.saturating_sub(height)) / 2,
            width,
            height,
        );
        self.panel.set(panel);
        Clear.render(panel, buf);
        let title = if self.suggested.is_some() {
            format!(
                " Model tier: {} (no benchmark data, please confirm) ",
                self.model
            )
        } else {
            format!(" Model tier: {} ", self.model)
        };
        let block = Block::default()
            .title(title)
            .title_style(self.theme.title_style())
            .borders(Borders::ALL)
            .border_style(self.theme.style(SemanticRole::Tool))
            .style(
                self.theme
                    .style_bg(SemanticRole::CanvasFg, SemanticRole::CanvasBg),
            );
        let inner = block.inner(panel);
        block.render(panel, buf);
        let visible_count = inner.height.saturating_sub(1) as usize;
        self.rows
            .set((inner.height, self.first_visible, visible_count));
        let mut lines: Vec<Line<'static>> = self
            .tiers
            .iter()
            .skip(self.first_visible)
            .take(visible_count)
            .enumerate()
            .map(|(i, tier)| {
                let idx = self.first_visible + i;
                let is_selected = idx == self.selected;
                let is_current = *tier == self.current;
                let label = match tier {
                    None => "auto (detect from capabilities)",
                    Some(ModelTier::Small) => "small (4k-32k context, minimal tools)",
                    Some(ModelTier::Mid) => "mid (32k-128k context, full tools)",
                    Some(ModelTier::Frontier) => "frontier (128k+ context, full capabilities)",
                };
                let mut style = self.theme.style(SemanticRole::CanvasFg);
                if is_selected {
                    style = style.add_modifier(Modifier::REVERSED);
                }
                if is_current && !is_selected {
                    style = style.add_modifier(Modifier::BOLD);
                }
                let is_suggested = self.suggested.is_some() && *tier == self.suggested;
                let prefix = if is_suggested {
                    "◆ "
                } else if is_current {
                    "● "
                } else {
                    "○ "
                };
                Line::from(vec![Span::styled(format!("{prefix}{label}"), style)])
            })
            .collect();
        if lines.is_empty() {
            lines.push(Line::from(vec![Span::styled(
                "No tiers available",
                self.theme.style(SemanticRole::CanvasMuted),
            )]));
        }
        Paragraph::new(lines)
            .alignment(Alignment::Left)
            .render(inner, buf);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::theme::Theme;

    fn test_theme() -> Arc<Theme> {
        Theme::default_dark()
    }

    #[test]
    fn test_tier_picker_new() {
        let picker = TierPicker::new(test_theme());
        assert!(!picker.is_visible());
    }

    #[test]
    fn test_tier_picker_show_hide() {
        let mut picker = TierPicker::new(test_theme());
        picker.show("test-model", Some(ModelTier::Mid));
        assert!(picker.is_visible());
        assert_eq!(picker.current, Some(ModelTier::Mid));
        picker.hide();
        assert!(!picker.is_visible());
    }

    #[test]
    fn test_tier_picker_selection() {
        let mut picker = TierPicker::new(test_theme());
        picker.show("test-model", Some(ModelTier::Mid));
        // Initial selection should be on current
        assert_eq!(picker.selected, 2); // None, Small, Mid, Frontier
        picker.move_selection(1);
        assert_eq!(picker.selected, 3);
        picker.move_selection(-2);
        assert_eq!(picker.selected, 1);
        picker.accept();
        assert_eq!(picker.take_selection(), Some(Some(ModelTier::Small)));
    }

    #[test]
    fn test_tier_picker_auto_selection_distinct_from_cancel() {
        let mut picker = TierPicker::new(test_theme());
        picker.show("test-model", Some(ModelTier::Mid));
        // Move to index 0 ("auto")
        picker.move_selection(-10);
        assert_eq!(picker.selected, 0);
        picker.accept();
        assert_eq!(picker.take_selection(), Some(None));

        // Esc should produce None (cancelled), not Some(None)
        picker.show("test-model", Some(ModelTier::Mid));
        picker.hide();
        assert_eq!(picker.take_selection(), None);
    }

    #[test]
    fn offer_highlights_the_guess_and_has_no_current_tier() {
        let mut picker = TierPicker::new(test_theme());
        picker.offer("test-model", ModelTier::Frontier);
        assert!(picker.is_visible());
        assert_eq!(picker.current, None, "nothing is saved yet");
        assert_eq!(picker.selected, 3, "Frontier row is highlighted");
        picker.accept();
        assert_eq!(picker.take_selection(), Some(Some(ModelTier::Frontier)));
        // Opening the normal picker afterwards clears the guess.
        picker.show("test-model", None);
        assert_eq!(picker.suggested, None);
    }
}
