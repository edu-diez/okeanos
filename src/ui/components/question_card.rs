//! Question card — the composer view for the `ask` tool (M42), per tui-design.md §5.
//!
//! `↑`/`↓`, `Tab` or `1`–`9` move the
//! selection, `Enter` confirms, a click selects (a second click on the selected row
//! confirms), and an "Other…" row opens a text field (the card starts there for a question
//! without options). `Esc` or `Ctrl+C` dismisses the question. Several open questions
//! (concurrent sub-agents) queue: the oldest shows first.

use super::overlay::{self, Tone};
use crate::events::{Answer, Question};
use crate::ui::theme::{SemanticRole, Theme};
use ratatui::{
    buffer::Buffer,
    layout::Rect as RRect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Widget},
};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::Arc;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Question rows shown before an explicit `…`.
const QUESTION_ROWS: usize = 6;

/// Label of the row that opens the text field.
const OTHER_LABEL: &str = "Other…";

/// Question card state.
#[derive(Debug)]
pub struct QuestionCard {
    queue: VecDeque<Question>,
    /// Selected row: an option, or `options.len()` for "Other…".
    selected: usize,
    /// Whether the text field has the focus.
    typing: bool,
    input: String,
    /// Cursor as a character index into `input`.
    cursor: usize,
    theme: Arc<Theme>,
    /// `(row, rect)` of each option row from the last render, for mouse hit-testing.
    row_rects: RefCell<Vec<(usize, RRect)>>,
}

impl QuestionCard {
    pub fn new(theme: Arc<Theme>) -> Self {
        Self {
            queue: VecDeque::new(),
            selected: 0,
            typing: false,
            input: String::new(),
            cursor: 0,
            theme,
            row_rects: RefCell::new(Vec::new()),
        }
    }

    /// Set the theme (for runtime theme switching).
    pub fn set_theme(&mut self, theme: Arc<Theme>) {
        self.theme = theme;
    }

    /// Whether a question is open.
    pub fn is_visible(&self) -> bool {
        !self.queue.is_empty()
    }

    /// The question being shown.
    pub fn current(&self) -> Option<&Question> {
        self.queue.front()
    }

    /// Questions waiting behind the one being shown.
    pub fn queued(&self) -> usize {
        self.queue.len().saturating_sub(1)
    }

    /// Open a question; it queues behind any that are already open.
    pub fn show(&mut self, question: Question) {
        if self.queue.iter().any(|q| q.id == question.id) {
            return;
        }
        self.queue.push_back(question);
        if self.queue.len() == 1 {
            self.reset();
        }
    }

    /// Drop the question with this id (answered elsewhere, or its asker is gone).
    pub fn resolve(&mut self, id: &str) {
        self.remove_where(|q| q.id == id);
    }

    /// Drop every question whose id starts with `prefix` (a finished sub-agent's).
    pub fn dismiss_prefix(&mut self, prefix: &str) {
        self.remove_where(|q| q.id.starts_with(prefix));
    }

    /// Drop every open question (the turn ended).
    pub fn dismiss_all(&mut self) {
        self.queue.clear();
        self.reset();
    }

    fn remove_where(&mut self, matches: impl Fn(&Question) -> bool) {
        let front = self.queue.front().map(|q| q.id.clone());
        self.queue.retain(|q| !matches(q));
        if self.queue.front().map(|q| &q.id) != front.as_ref() {
            self.reset();
        }
    }

    /// Start the front question afresh: first row selected, text field only when there are
    /// no options to choose from.
    fn reset(&mut self) {
        self.row_rects.get_mut().clear();
        self.selected = 0;
        self.input.clear();
        self.cursor = 0;
        self.typing = self.queue.front().is_some_and(|q| q.options.is_empty());
    }

    /// Selectable rows: the options, plus "Other…" when free text is allowed alongside them.
    fn row_count(&self) -> usize {
        self.queue.front().map_or(0, |q| {
            q.options.len() + usize::from(q.allow_free_text && !q.options.is_empty())
        })
    }

    fn finish(&mut self, answer: Answer) -> Option<Answer> {
        self.queue.pop_front();
        self.reset();
        Some(answer)
    }

    fn cancel(&mut self) -> Option<Answer> {
        let id = self.queue.front()?.id.clone();
        self.finish(Answer::cancelled(id))
    }

    /// Confirm the selected row: answer with the option, or open the text field.
    fn confirm(&mut self) -> Option<Answer> {
        let question = self.queue.front()?;
        match question.options.get(self.selected) {
            Some(option) => {
                let answer =
                    Answer::choice(question.id.clone(), self.selected, option.label.clone());
                self.finish(answer)
            }
            None => {
                self.typing = true;
                None
            }
        }
    }

    fn submit_text(&mut self) -> Option<Answer> {
        let text = self.input.trim().to_string();
        if text.is_empty() {
            return None;
        }
        let id = self.queue.front()?.id.clone();
        self.finish(Answer::text(id, text))
    }

    fn move_selection(&mut self, delta: isize) {
        let rows = self.row_count();
        if rows > 0 {
            self.selected = self.selected.saturating_add_signed(delta).min(rows - 1);
        }
    }

    fn byte_at(&self, char_index: usize) -> usize {
        self.input
            .char_indices()
            .nth(char_index)
            .map_or(self.input.len(), |(i, _)| i)
    }

    fn insert(&mut self, text: &str) {
        let at = self.byte_at(self.cursor);
        self.input.insert_str(at, text);
        self.cursor += text.chars().count();
    }

    /// Insert pasted text into the field (line breaks become spaces, other control
    /// characters are dropped). A paste while choosing from options opens the field.
    pub fn paste(&mut self, text: &str) {
        let Some(question) = self.queue.front() else {
            return;
        };
        if !self.typing && !(question.allow_free_text && self.selected >= question.options.len()) {
            return;
        }
        self.typing = true;
        let cleaned: String = text
            .chars()
            .map(|c| {
                if c == '\n' || c == '\r' || c == '\t' {
                    ' '
                } else {
                    c
                }
            })
            .filter(|c| !c.is_control())
            .collect();
        self.insert(&cleaned);
    }

    /// Handle a key. Returns the answer once the question is resolved.
    pub fn handle_key(&mut self, key: crossterm::event::KeyEvent) -> Option<Answer> {
        use crossterm::event::{KeyCode, KeyModifiers};
        if !self.is_visible() {
            return None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            return self.cancel();
        }
        if self.typing {
            return self.handle_text_key(key);
        }
        match key.code {
            KeyCode::Esc => return self.cancel(),
            KeyCode::Enter => return self.confirm(),
            KeyCode::Up | KeyCode::BackTab => self.move_selection(-1),
            KeyCode::Down | KeyCode::Tab => self.move_selection(1),
            KeyCode::Home => self.selected = 0,
            KeyCode::End => self.selected = self.row_count().saturating_sub(1),
            KeyCode::Char(c @ '1'..='9') if !ctrl => {
                let n = c as usize - '1' as usize;
                if n < self.row_count() {
                    self.selected = n;
                }
            }
            _ => {}
        }
        None
    }

    fn handle_text_key(&mut self, key: crossterm::event::KeyEvent) -> Option<Answer> {
        use crossterm::event::{KeyCode, KeyModifiers};
        match key.code {
            KeyCode::Enter => return self.submit_text(),
            KeyCode::Esc => {
                // Back to the options; a question without any has nowhere to go back to.
                if self.queue.front().is_some_and(|q| !q.options.is_empty()) {
                    self.typing = false;
                } else {
                    return self.cancel();
                }
            }
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(self.input.chars().count()),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.input.chars().count(),
            KeyCode::Backspace if self.cursor > 0 => {
                let (start, end) = (self.byte_at(self.cursor - 1), self.byte_at(self.cursor));
                self.input.replace_range(start..end, "");
                self.cursor -= 1;
            }
            KeyCode::Delete if self.cursor < self.input.chars().count() => {
                let (start, end) = (self.byte_at(self.cursor), self.byte_at(self.cursor + 1));
                self.input.replace_range(start..end, "");
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.insert(c.encode_utf8(&mut [0; 4]));
            }
            _ => {}
        }
        None
    }

    /// Handle a mouse event. The wheel moves the selection; a click on an option selects it
    /// and a click on the selected row confirms it. Clicks elsewhere are swallowed.
    pub fn handle_mouse(&mut self, mouse: crossterm::event::MouseEvent) -> Option<Answer> {
        use crossterm::event::{MouseButton, MouseEventKind};
        if !self.is_visible() || self.typing {
            return None;
        }
        match mouse.kind {
            MouseEventKind::ScrollUp => self.move_selection(-1),
            MouseEventKind::ScrollDown => self.move_selection(1),
            MouseEventKind::Down(MouseButton::Left) => {
                let hit = self
                    .row_rects
                    .borrow()
                    .iter()
                    .find(|(_, r)| super::rect_contains(*r, mouse.column, mouse.row))
                    .map(|(row, _)| *row)?;
                if hit == self.selected {
                    return self.confirm();
                }
                self.selected = hit;
            }
            _ => {}
        }
        None
    }

    pub(super) fn required_height(&self, width: u16) -> Option<u16> {
        let question = self.current()?;
        let width = self.inner_width(width);
        let prompt = super::wrap_text(&question.question, width);
        let controls = if self.typing {
            self.text_rows(question, width)
        } else {
            self.option_rows(question, width, true, true)
        };
        let height = prompt.len().min(QUESTION_ROWS) + 1 + controls.len();
        Some(
            u16::try_from(height)
                .unwrap_or(u16::MAX)
                .saturating_add(overlay::chrome_height()),
        )
    }

    fn inner_width(&self, width: u16) -> usize {
        usize::from(width.saturating_sub(overlay::chrome_width(&self.theme))).max(1)
    }

    /// Render into the rectangle reserved by the composer.
    pub fn render(&self, area: RRect, buf: &mut Buffer) {
        let Some(question) = self.queue.front() else {
            return;
        };
        self.row_rects.borrow_mut().clear();

        let title = match self.queued() {
            0 => "Question".to_string(),
            n => format!("Question · {n} more waiting"),
        };
        let hint = self.hint();
        let inner = overlay::modal_frame(buf, area, &title, Some(&hint), Tone::Warn, &self.theme);
        if inner.is_empty() {
            return;
        }
        let width = usize::from(inner.width);
        let height = usize::from(inner.height);
        let mut prompt = super::wrap_text(&question.question, width);
        let prompt_rows = prompt.len().min(QUESTION_ROWS);
        let control_room = height - usize::from(prompt_rows > 0 && height > 1);

        let mut controls = if self.typing {
            self.text_rows(question, width)
        } else {
            let mut options = self.option_rows(question, width, true, true);
            if prompt_rows + 1 + options.len() > height {
                options = self.option_rows(question, width, true, false);
            }
            if options.len() > control_room {
                options = self.option_rows(question, width, false, false);
            }
            options
        };
        if controls.len() > control_room {
            // Drop the text field label or scroll options so the active control is visible.
            let last = if self.typing {
                controls.len() - 1
            } else {
                self.selected
            };
            let start = (last + 1).saturating_sub(control_room);
            controls.drain(..start);
            controls.truncate(control_room);
        }
        let remaining = height - controls.len();
        let gap = usize::from(remaining > 1 && prompt_rows > 0);
        let keep = (remaining - gap).min(prompt_rows);
        if prompt.len() > keep {
            prompt.truncate(keep);
            if let Some(last) = prompt.last_mut() {
                *last = fit(&format!("{} …", last.trim_end()), width);
            }
        }

        let mut lines: Vec<Line> = prompt
            .into_iter()
            .map(|l| Line::from(Span::styled(l, self.theme.style(SemanticRole::CanvasFg))))
            .collect();
        if gap > 0 {
            lines.push(Line::default());
        }
        let first_row_y = inner.y + lines.len() as u16;
        let mut rects = Vec::new();
        for (i, (line, row)) in controls.into_iter().enumerate() {
            if let Some(row) = row {
                let rect = RRect::new(inner.x, first_row_y + i as u16, inner.width, 1);
                rects.push((row, rect));
            }
            lines.push(line);
        }
        *self.row_rects.borrow_mut() = rects;
        Paragraph::new(lines).render(inner, buf);
    }

    fn hint(&self) -> String {
        let Some(question) = self.queue.front() else {
            return String::new();
        };
        if self.typing && question.options.is_empty() {
            "Enter send · Esc cancel".to_string()
        } else if self.typing {
            "Enter send · Esc back · Ctrl+C cancel".to_string()
        } else {
            let keys = format!("↑/↓ or 1-{} choose", self.row_count().max(1));
            format!("{keys} · Enter confirm · Esc cancel")
        }
    }

    /// The option rows as `(line, selectable row)`. Every option's description is shown
    /// when `all_descriptions`, otherwise only the selected one's.
    fn option_rows(
        &self,
        question: &Question,
        width: usize,
        descriptions: bool,
        all_descriptions: bool,
    ) -> Vec<(Line<'static>, Option<usize>)> {
        let mut rows = Vec::new();
        let labels = question
            .options
            .iter()
            .map(|o| (o.label.as_str(), o.description.as_deref()))
            .chain(
                (question.allow_free_text && !question.options.is_empty())
                    .then_some((OTHER_LABEL, None)),
            );
        for (i, (label, description)) in labels.enumerate() {
            let selected = i == self.selected;
            let head = format!("{}. ", i + 1);
            let head_w = overlay::MARKER.width() + head.width();
            let label = fit(label, width.saturating_sub(head_w));
            let style = self.theme.style(SemanticRole::CanvasFg);
            rows.push((
                overlay::selected_row(
                    vec![Span::styled(head, style), Span::styled(label, style)],
                    width,
                    selected,
                    &self.theme,
                ),
                Some(i),
            ));
            if let Some(description) = description
                && descriptions
                && (all_descriptions || selected)
            {
                let indent = " ".repeat(head_w);
                let muted = self.theme.style(SemanticRole::CanvasMuted);
                let flat: String = description
                    .chars()
                    .map(|c| if c.is_control() { '·' } else { c })
                    .collect();
                for line in super::wrap_text(&flat, width.saturating_sub(indent.len()).max(1)) {
                    rows.push((
                        Line::from(vec![Span::raw(indent.clone()), Span::styled(line, muted)]),
                        None,
                    ));
                }
            }
        }
        rows
    }

    /// The text field: a label, then the input with its cursor as a reversed cell. The field
    /// scrolls horizontally so the cursor stays visible.
    fn text_rows(&self, question: &Question, width: usize) -> Vec<(Line<'static>, Option<usize>)> {
        let label = if question.options.is_empty() {
            "Your answer:"
        } else {
            "Your answer (Other…):"
        };
        let room = width.saturating_sub(2).max(1);
        let chars: Vec<char> = self.input.chars().collect();
        let plain = self.theme.style(SemanticRole::CanvasFg);
        let under = chars.get(self.cursor).copied().unwrap_or(' ');
        let mut used = under.width().unwrap_or(0).max(1);
        let mut start = self.cursor;
        for c in chars[..self.cursor].iter().rev() {
            used += c.width().unwrap_or(0);
            if used > room {
                break;
            }
            start -= 1;
        }
        let before: String = chars[start..self.cursor].iter().collect();
        let after: String = chars.iter().skip(self.cursor + 1).take(room).collect();
        let cursor: Style = plain.add_modifier(Modifier::REVERSED);
        vec![
            (
                Line::from(Span::styled(
                    label.to_string(),
                    self.theme.style(SemanticRole::CanvasMuted),
                )),
                None,
            ),
            (
                Line::from(vec![
                    Span::styled("› ", self.theme.style(SemanticRole::Accent)),
                    Span::styled(before, plain),
                    Span::styled(under.to_string(), cursor),
                    Span::styled(after, plain),
                ]),
                None,
            ),
        ]
    }
}

/// `text` on one row of `width` cells: control characters become `·`, and a longer text
/// is cut with an explicit `…`.
fn fit(text: &str, width: usize) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c.is_control() { '·' } else { c })
        .collect();
    if flat.width() <= width {
        return flat;
    }
    let mut out = String::new();
    let mut used = 0;
    for c in flat.chars() {
        let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if used + w + 1 > width {
            break;
        }
        out.push(c);
        used += w;
    }
    format!("{}…", out.trim_end())
}

impl Default for QuestionCard {
    fn default() -> Self {
        Self::new(Theme::default_dark())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{AnswerStatus, QuestionOption};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn card() -> QuestionCard {
        QuestionCard::new(Theme::default_dark())
    }

    fn question(id: &str, options: &[(&str, Option<&str>)], free_text: bool) -> Question {
        Question {
            id: id.into(),
            question: "Which database should the service use?".into(),
            options: options
                .iter()
                .map(|(label, description)| QuestionOption {
                    label: (*label).into(),
                    description: description.map(Into::into),
                })
                .collect(),
            allow_free_text: free_text,
        }
    }

    fn choices() -> Question {
        question(
            "q1",
            &[
                ("SQLite", Some("embedded, zero setup")),
                ("Postgres", Some("hosted, concurrent writers")),
            ],
            true,
        )
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn type_text(card: &mut QuestionCard, text: &str) {
        for c in text.chars() {
            card.handle_key(key(KeyCode::Char(c)));
        }
    }

    fn screen(card: &QuestionCard, w: u16, h: u16) -> String {
        let area = RRect::new(0, 0, w, h);
        let mut buf = Buffer::empty(area);
        card.render(area, &mut buf);
        (0..h)
            .map(|y| {
                (0..w)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn options_render_at_both_sizes_with_a_marker_on_the_selection() {
        for (w, h) in [(80, 24), (120, 40)] {
            let mut card = card();
            card.show(choices());
            let text = screen(&card, w, h);
            for expected in [
                "Question",
                "Which database should the service use?",
                "▸ 1. SQLite",
                "embedded, zero setup",
                "  2. Postgres",
                "hosted, concurrent writers",
                "  3. Other…",
                "↑/↓ or 1-3 choose · Enter confirm · Esc cancel",
            ] {
                assert!(
                    text.contains(expected),
                    "{w}x{h}: {expected:?} missing:\n{text}"
                );
            }
        }
    }

    #[test]
    fn arrows_and_number_keys_move_and_enter_confirms() {
        let mut card = card();
        card.show(choices());
        card.handle_key(key(KeyCode::Down));
        assert_eq!(card.selected, 1);
        card.handle_key(key(KeyCode::Char('1')));
        assert_eq!(card.selected, 0);
        card.handle_key(key(KeyCode::Char('9')));
        assert_eq!(card.selected, 0, "no ninth row");
        card.handle_key(key(KeyCode::Char('2')));
        assert!(card.is_visible(), "a number only selects");

        let answer = card.handle_key(key(KeyCode::Enter)).unwrap();
        assert_eq!(answer, Answer::choice("q1", 1, "Postgres"));
        assert!(!card.is_visible());
    }

    #[test]
    fn the_other_row_opens_a_text_field_and_esc_goes_back() {
        let mut card = card();
        card.show(choices());
        card.handle_key(key(KeyCode::Char('3')));
        assert!(card.handle_key(key(KeyCode::Enter)).is_none());
        assert!(card.typing);
        let text = screen(&card, 80, 24);
        assert!(text.contains("Your answer (Other…):") && text.contains("Enter send · Esc back"));

        type_text(&mut card, "MySQL");
        card.handle_key(key(KeyCode::Left));
        card.handle_key(key(KeyCode::Backspace));
        type_text(&mut card, "Q");
        card.handle_key(key(KeyCode::Home));
        card.handle_key(key(KeyCode::Delete));
        assert_eq!(card.input, "ySQL");

        card.handle_key(key(KeyCode::Esc));
        assert!(
            !card.typing && card.is_visible(),
            "Esc returns to the options"
        );
    }

    #[test]
    fn typed_text_is_the_answer_and_blank_text_is_not() {
        let mut card = card();
        card.show(choices());
        card.handle_key(key(KeyCode::End));
        card.handle_key(key(KeyCode::Enter));
        type_text(&mut card, "   ");
        assert!(
            card.handle_key(key(KeyCode::Enter)).is_none(),
            "blank is not an answer"
        );
        type_text(&mut card, "MySQL ");
        let answer = card.handle_key(key(KeyCode::Enter)).unwrap();
        assert_eq!(answer, Answer::text("q1", "MySQL"));
    }

    #[test]
    fn a_question_without_options_starts_in_the_text_field() {
        let mut card = card();
        card.show(question("q2", &[], true));
        let text = screen(&card, 80, 24);
        assert!(
            text.contains("Your answer:") && text.contains("Enter send · Esc cancel"),
            "{text}"
        );
        type_text(&mut card, "port 8080");
        card.paste(" or\n9090");
        assert_eq!(card.input, "port 8080 or 9090");
        assert_eq!(
            card.handle_key(key(KeyCode::Enter)).unwrap(),
            Answer::text("q2", "port 8080 or 9090")
        );
    }

    #[test]
    fn esc_and_ctrl_c_cancel_the_question() {
        for cancel in [
            key(KeyCode::Esc),
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        ] {
            let mut card = card();
            card.show(choices());
            let answer = card.handle_key(cancel).unwrap();
            assert_eq!(answer.status, AnswerStatus::Cancelled);
            assert_eq!(answer.id, "q1");
            assert!(!card.is_visible());
        }
        // Esc in a text-only question cancels too; Ctrl+C does while typing with options.
        let mut card = card();
        card.show(question("q2", &[], true));
        assert_eq!(
            card.handle_key(key(KeyCode::Esc)).unwrap().status,
            AnswerStatus::Cancelled
        );
        let mut card = QuestionCard::default();
        card.show(choices());
        card.handle_key(key(KeyCode::End));
        card.handle_key(key(KeyCode::Enter));
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(
            card.handle_key(ctrl_c).unwrap().status,
            AnswerStatus::Cancelled
        );
    }

    #[test]
    fn clicks_select_then_confirm_and_outside_clicks_do_nothing() {
        use crate::ui::components::test_util::click;
        let mut card = card();
        card.show(choices());
        let area = RRect::new(0, 0, 80, 24);
        card.render(area, &mut Buffer::empty(area));
        let rows = card.row_rects.borrow().clone();
        assert_eq!(rows.len(), 3);

        let second = rows[1].1;
        assert!(card.handle_mouse(click(second.x + 3, second.y)).is_none());
        assert_eq!(card.selected, 1, "the first click selects");
        card.render(area, &mut Buffer::empty(area));
        let answer = card.handle_mouse(click(second.x + 3, second.y)).unwrap();
        assert_eq!(answer, Answer::choice("q1", 1, "Postgres"));

        card.show(choices());
        card.render(area, &mut Buffer::empty(area));
        assert!(card.handle_mouse(click(0, 0)).is_none());
        assert!(card.is_visible() && card.selected == 0);
    }

    #[test]
    fn concurrent_questions_queue_and_can_be_dropped_by_id_or_prefix() {
        let mut card = card();
        card.show(choices());
        card.show(question("subagent-1/question-1", &[], true));
        card.show(question("subagent-1/question-2", &[], true));
        assert_eq!(card.queued(), 2);
        assert!(screen(&card, 80, 24).contains("Question · 2 more waiting"));

        card.handle_key(key(KeyCode::Enter));
        assert_eq!(card.current().unwrap().id, "subagent-1/question-1");
        assert!(card.typing, "the next question starts afresh");

        card.dismiss_prefix("subagent-1/");
        assert!(!card.is_visible());

        card.show(choices());
        card.resolve("other");
        assert!(card.is_visible());
        card.resolve("q1");
        assert!(!card.is_visible());
        card.show(choices());
        card.dismiss_all();
        assert!(!card.is_visible());
    }

    #[test]
    fn a_crowded_card_still_fits_a_small_terminal_and_cuts_visibly() {
        let options: Vec<(String, String)> = (1..=8)
            .map(|i| {
                (
                    format!("Option {i}"),
                    format!("a fairly long description for option {i}"),
                )
            })
            .collect();
        let borrowed: Vec<(&str, Option<&str>)> = options
            .iter()
            .map(|(l, d)| (l.as_str(), Some(d.as_str())))
            .collect();
        let mut long = question("q1", &borrowed, true);
        long.question = "word ".repeat(300);
        let mut card = card();
        card.show(long);
        let text = screen(&card, 80, 24);
        assert!(
            text.contains("▸ 1. Option 1") && text.contains("9. Other…"),
            "{text}"
        );
        assert!(
            text.lines()
                .any(|line| line.contains("word") && line.contains('…')),
            "a cut question ends in an explicit ellipsis:\n{text}"
        );
        assert!(text.contains("Esc cancel"), "{text}");
    }

    #[test]
    fn a_short_composer_keeps_the_selected_option_and_text_field_visible() {
        let mut card = card();
        let mut q = choices();
        q.question = "A long question ".repeat(50);
        card.show(q);
        card.handle_key(key(KeyCode::End));
        let text = screen(&card, 50, 7);
        assert!(text.contains('…') && text.contains("▸ 3. Other…"), "{text}");

        card.handle_key(key(KeyCode::Enter));
        card.paste("a custom answer");
        let text = screen(&card, 50, 6);
        assert!(text.contains("› a custom answer"), "{text}");
    }

    #[test]
    fn long_labels_are_cut_with_an_ellipsis_and_control_characters_are_drawn_as_dots() {
        let mut q = question("q1", &[("x\u{7}y", None), ("z", None)], false);
        q.options[1].label = "w".repeat(200);
        let mut card = card();
        card.show(q);
        let text = screen(&card, 80, 24);
        assert!(text.contains("x·y") && text.contains('…'), "{text}");
    }

    #[test]
    fn option_descriptions_wrap_under_the_label() {
        let description = "Tabs inside the right rail (sidebar) to switch between the todo panel, \
                           fleet/agents view, and the log tail without leaving the layout.";
        let q = question("q1", &[("Right-rail tabs", Some(description))], false);
        let mut wrap_card = card();
        wrap_card.show(q);
        let text = screen(&wrap_card, 80, 24);
        let wrapped: Vec<_> = text
            .lines()
            .filter_map(|line| line.strip_prefix("│       ")?.strip_suffix('│'))
            .map(str::trim_end)
            .filter(|line| !line.is_empty())
            .collect();
        assert!(
            text.contains("1. Right-rail tabs") && wrapped.len() > 1,
            "description should wrap instead of cutting with …:\n{text}"
        );
        assert_eq!(wrapped.join(" "), description);
        // Control characters in a description become dots and still wrap.
        let q = question(
            "q2",
            &[(
                "A",
                Some("line\u{7}one and then the rest of a long muted description goes here"),
            )],
            false,
        );
        let mut ctrl_card = card();
        ctrl_card.show(q);
        let text = screen(&ctrl_card, 50, 24);
        assert!(text.contains("line·one"), "{text}");
    }
}
