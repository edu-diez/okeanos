//! Diff rendering shared by the conversation pane and the approval modal (M40).
//!
//! Added and removed lines carry `+`/`-` prefixes as well as color, so a diff stays readable
//! without color. Rows wrap with a hanging indent under the line-number gutter.

use crate::events::{ChangeKind, FileDiff};
use crate::tool::diff::{LineKind, parse_unified};
use crate::ui::components::wrap_line;
use crate::ui::theme::{SemanticRole, Theme};
use ratatui::text::{Line, Span};

/// Rendered diff rows and how many were left out by a row limit.
pub struct DiffRows {
    pub lines: Vec<Line<'static>>,
    pub hidden: usize,
}

/// One-line summary for a collapsed row: path, kind, and `+N −M` (or why there is no diff).
pub fn summary_spans(theme: &Theme, diff: &FileDiff) -> Vec<Span<'static>> {
    let mut spans = vec![Span::styled(
        diff.path.clone(),
        theme.style(SemanticRole::System),
    )];
    if diff.error.is_some() {
        spans.push(Span::styled(
            " ✗ preview failed",
            theme.style(SemanticRole::Error),
        ));
        return spans;
    }
    let label = match diff.change {
        ChangeKind::Create => Some(" new"),
        ChangeKind::Delete => Some(" deleted"),
        ChangeKind::Modify => None,
    };
    if let Some(label) = label {
        spans.push(Span::styled(label, theme.style(SemanticRole::CanvasMuted)));
    }
    if diff.added > 0 || diff.removed > 0 {
        spans.push(Span::styled(
            format!(" +{}", diff.added),
            theme.style(SemanticRole::DiffAdd),
        ));
        spans.push(Span::styled(
            format!(" −{}", diff.removed),
            theme.style(SemanticRole::DiffRemove),
        ));
    } else if let Some(note) = &diff.note {
        spans.push(Span::styled(
            format!(" ({note})"),
            theme.style(SemanticRole::CanvasMuted),
        ));
    }
    spans
}

/// Render `diff` as rows no wider than `width` cells, each starting with `indent`.
/// With `limit`, at most that many rows are kept and `hidden` counts the rest.
pub fn render_rows(
    theme: &Theme,
    diff: &FileDiff,
    width: usize,
    indent: &str,
    limit: Option<usize>,
) -> DiffRows {
    let muted = theme.style(SemanticRole::CanvasMuted);
    let rail = theme.style(SemanticRole::Faint);
    let indent_w = unicode_width::UnicodeWidthStr::width(indent);
    let mut lines: Vec<Line<'static>> = Vec::new();

    let plain = |text: String, role: SemanticRole, lines: &mut Vec<Line<'static>>| {
        let line = Line::from(vec![
            Span::styled(indent.to_string(), rail),
            Span::styled(clean(&text), theme.style(role)),
        ]);
        lines.extend(wrap_line(line, width, 1, indent_w));
    };

    if let Some(error) = &diff.error {
        plain(
            format!("✗ preview failed: {error}"),
            SemanticRole::Error,
            &mut lines,
        );
    } else {
        let hunks = parse_unified(&diff.unified);
        let top = hunks
            .iter()
            .flat_map(|h| h.lines.iter().filter_map(|l| l.number))
            .max()
            .unwrap_or(0);
        let gutter_w = top.to_string().len().max(2);
        let hang = indent_w + gutter_w + 1 + 2;
        for hunk in &hunks {
            plain(hunk.header.clone(), SemanticRole::CanvasMuted, &mut lines);
            for l in &hunk.lines {
                let (sign, role) = match l.kind {
                    LineKind::Added => ("+ ", SemanticRole::DiffAdd),
                    LineKind::Removed => ("- ", SemanticRole::DiffRemove),
                    LineKind::Context => ("  ", SemanticRole::System),
                    LineKind::Marker => ("  ", SemanticRole::CanvasMuted),
                };
                let number = l
                    .number
                    .map_or_else(|| " ".repeat(gutter_w), |n| format!("{n:>gutter_w$}"));
                let (sign_style, text_style) = match l.kind {
                    LineKind::Marker => (muted, muted),
                    _ => (theme.style(role), theme.style(role)),
                };
                let line = Line::from(vec![
                    Span::styled(indent.to_string(), rail),
                    Span::styled(format!("{number} "), muted),
                    Span::styled(sign, sign_style),
                    Span::styled(clean(&l.text), text_style),
                ]);
                lines.extend(wrap_line(line, width, 3, hang));
            }
        }
        if let Some(note) = &diff.note {
            plain(note.clone(), SemanticRole::CanvasMuted, &mut lines);
        }
    }

    let hidden = match limit {
        Some(max) if lines.len() > max => {
            let hidden = lines.len() - max;
            lines.truncate(max);
            hidden
        }
        _ => 0,
    };
    DiffRows { lines, hidden }
}

/// The "… N more" row that replaces the rows beyond a limit.
pub fn more_row(theme: &Theme, hidden: usize, indent: &str) -> Line<'static> {
    Line::from(vec![
        Span::styled(indent.to_string(), theme.style(SemanticRole::Faint)),
        Span::styled(
            format!("… {hidden} more lines · click or Enter to show all"),
            theme.style(SemanticRole::CanvasMuted),
        ),
    ])
}

/// Make file content safe to draw: tabs become spaces and other control characters
/// (such as escape sequences) are shown as `·` so they can't drive the terminal.
pub(crate) fn clean(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() && c != '\t' { '·' } else { c })
        .collect::<String>()
        .replace('\t', "    ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::diff::{FileChange, Snapshot};

    fn diff(old: &str, new: &str) -> FileDiff {
        FileChange::new(
            "src/a.rs",
            Snapshot::Text(old.to_string()),
            Snapshot::Text(new.to_string()),
        )
        .to_diff()
    }

    fn text(lines: &[Line]) -> Vec<String> {
        lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect()
    }

    #[test]
    fn rows_carry_numbers_and_prefixes() {
        let theme = Theme::default_dark();
        let rows = render_rows(&theme, &diff("a\nb\nc\n", "a\nB\nc\n"), 40, "", None);
        assert_eq!(
            text(&rows.lines),
            ["@@ -1,3 +1,3 @@", " 1   a", " 2 - b", " 2 + B", " 3   c"]
        );
        assert_eq!(rows.hidden, 0);
        let removed = &rows.lines[2].spans[2];
        assert_eq!(removed.style, theme.style(SemanticRole::DiffRemove));
    }

    #[test]
    fn long_lines_wrap_under_the_text_and_never_exceed_the_width() {
        let theme = Theme::default_dark();
        let long = "alpha beta gamma delta epsilon zeta eta theta iota kappa";
        let rows = render_rows(&theme, &diff("x\n", &format!("{long}\n")), 24, "│ ", None);
        assert!(rows.lines.iter().all(|l| l.width() <= 24));
        let wrapped = text(&rows.lines);
        assert!(wrapped.len() > 3, "{wrapped:?}");
        assert!(
            wrapped[3].starts_with("       delta"),
            "hanging indent: {wrapped:?}"
        );
    }

    #[test]
    fn limit_hides_rows_and_reports_how_many() {
        let theme = Theme::default_dark();
        let new: String = (0..50).map(|i| format!("l{i}\n")).collect();
        let rows = render_rows(&theme, &diff("", &new), 40, "", Some(10));
        assert_eq!(rows.lines.len(), 10);
        assert_eq!(rows.hidden, 41);
        assert!(text(&[more_row(&theme, 41, "")])[0].starts_with("… 41 more"));
    }

    #[test]
    fn errors_and_notes_are_never_a_blank_diff() {
        let theme = Theme::default_dark();
        let failed = FileChange::failed("f", ChangeKind::Modify, "context mismatch").to_diff();
        let rows = render_rows(&theme, &failed, 60, "", None);
        assert_eq!(text(&rows.lines), ["✗ preview failed: context mismatch"]);
        assert!(text(&[Line::from(summary_spans(&theme, &failed))])[0].contains("preview failed"));

        let same = diff("x\n", "x\n");
        let rows = render_rows(&theme, &same, 60, "", None);
        assert_eq!(text(&rows.lines), ["no changes"]);
    }

    #[test]
    fn summary_shows_path_and_counts() {
        let theme = Theme::default_dark();
        let line = Line::from(summary_spans(&theme, &diff("a\nb\n", "a\nc\nd\n")));
        assert_eq!(text(&[line])[0], "src/a.rs +2 −1");
    }

    #[test]
    fn control_characters_are_not_drawn() {
        let theme = Theme::default_dark();
        let rows = render_rows(&theme, &diff("", "a\u{1b}[31mb\tc\n"), 60, "", None);
        let rendered = text(&rows.lines).join("\n");
        assert!(!rendered.contains('\u{1b}'));
        assert!(rendered.contains("a·[31mb    c"));
    }
}
