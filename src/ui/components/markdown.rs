//! Markdown rendering widget for the conversation pane.
//!
//! Parses markdown via `pulldown-cmark` and renders to ratatui `Line`/`Span`
//! with theme-aware colors. Supports syntax highlighting for code blocks via `syntect`.
//!
//! Feature-gated behind the `markdown` feature flag. When disabled, falls back to plain text.

use crate::ui::theme::{SemanticRole, Theme};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
#[cfg(feature = "markdown")]
use syntect::highlighting::Style as SyntectStyle;
#[cfg(feature = "markdown")]
use unicode_width::UnicodeWidthStr;

/// Render mode for markdown content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RenderMode {
    /// Always render as plain text.
    Plain,
    /// Always render with markdown formatting.
    Markdown,
    /// Interpret Markdown when present, preserving ordinary prose.
    #[default]
    Auto,
}

impl std::str::FromStr for RenderMode {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "plain" => Ok(RenderMode::Plain),
            "markdown" => Ok(RenderMode::Markdown),
            "auto" => Ok(RenderMode::Auto),
            _ => Err(format!("invalid render mode: {}", s)),
        }
    }
}

/// Main entry point: render markdown content to ratatui Lines.
pub fn render_markdown(
    content: &str,
    theme: &Theme,
    max_width: u16,
    mode: RenderMode,
) -> Vec<Line<'static>> {
    // If markdown feature is disabled or mode is Plain, render as plain text
    #[cfg(not(feature = "markdown"))]
    {
        let _ = (theme, max_width, mode); // suppress unused warnings
        return render_plain_text(content, theme);
    }

    #[cfg(feature = "markdown")]
    {
        match mode {
            RenderMode::Plain => render_plain_text(content, theme),
            RenderMode::Markdown | RenderMode::Auto => {
                render_markdown_internal(content, theme, max_width)
            }
        }
    }
}

/// Render plain text (fallback when markdown feature is disabled or mode is Plain).
fn render_plain_text(content: &str, theme: &Theme) -> Vec<Line<'static>> {
    content
        .lines()
        .map(|line| {
            Line::from(vec![Span::styled(
                line.to_string(),
                theme.style(SemanticRole::CanvasFg),
            )])
        })
        .collect()
}

#[cfg(feature = "markdown")]
fn render_markdown_internal(content: &str, theme: &Theme, max_width: u16) -> Vec<Line<'static>> {
    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
    use std::sync::OnceLock;
    use syntect::{highlighting::ThemeSet, parsing::SyntaxSet};

    let mut flow = MarkdownFlow {
        rule_style: theme.style(SemanticRole::CanvasBorder),
        ..MarkdownFlow::default()
    };
    let (mut bold, mut italic, mut strike) = (0usize, 0usize, 0usize);
    let mut heading = None::<pulldown_cmark::HeadingLevel>;
    let mut lists: Vec<Option<u64>> = Vec::new();
    let mut item_indents = Vec::new();
    let mut code = None::<(String, String)>;
    let mut link = None::<(String, String)>;
    let mut table = None::<Vec<Vec<Line<'static>>>>;
    let mut table_row = Vec::new();

    for event in Parser::new_ext(
        content,
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS,
    ) {
        match event {
            Event::Start(tag) => match tag {
                Tag::Heading { level, .. } => {
                    flow.separate();
                    heading = Some(level);
                }
                Tag::Paragraph => {}
                Tag::BlockQuote(_) => {
                    flow.flush();
                    flow.quotes += 1;
                }
                Tag::List(start) => {
                    flow.flush();
                    lists.push(start);
                }
                Tag::Item => {
                    flow.flush();
                    let marker = match lists.last_mut() {
                        Some(Some(next)) => {
                            let marker = format!("{next}. ");
                            *next = next.saturating_add(1);
                            marker
                        }
                        _ => "• ".to_string(),
                    };
                    flow.indent = item_indents.last().copied().unwrap_or(0);
                    flow.push(Span::styled(
                        marker.clone(),
                        theme.style(SemanticRole::CanvasMuted),
                    ));
                    flow.indent += marker.width();
                    item_indents.push(flow.indent);
                }
                Tag::CodeBlock(info) => {
                    flow.flush();
                    let lang = match info {
                        pulldown_cmark::CodeBlockKind::Fenced(lang) => {
                            lang.split_whitespace().next().unwrap_or("").to_string()
                        }
                        pulldown_cmark::CodeBlockKind::Indented => String::new(),
                    };
                    code = Some((lang, String::new()));
                }
                Tag::Emphasis => italic += 1,
                Tag::Strong => bold += 1,
                Tag::Strikethrough => strike += 1,
                Tag::Link { dest_url, .. } => {
                    link = Some((dest_url.to_string(), String::new()));
                }
                Tag::Table(_) => {
                    flow.separate();
                    table = Some(Vec::new());
                    flow.in_table = true;
                }
                Tag::TableHead | Tag::TableRow => table_row.clear(),
                _ => {}
            },
            Event::End(tag_end) => match tag_end {
                TagEnd::Heading(_) => {
                    heading = None;
                    flow.separate();
                }
                TagEnd::Paragraph => {
                    flow.flush();
                    if lists.is_empty() {
                        flow.separate();
                    }
                }
                TagEnd::BlockQuote(_) => {
                    flow.flush();
                    flow.quotes = flow.quotes.saturating_sub(1);
                }
                TagEnd::List(_) => {
                    flow.flush();
                    lists.pop();
                    if lists.is_empty() {
                        flow.separate();
                    }
                }
                TagEnd::Item => {
                    flow.flush();
                    item_indents.pop();
                    flow.indent = item_indents.last().copied().unwrap_or(0);
                }
                TagEnd::CodeBlock => {
                    if let Some((lang, text)) = code.take() {
                        static SYNTAXES: OnceLock<SyntaxSet> = OnceLock::new();
                        static THEMES: OnceLock<ThemeSet> = OnceLock::new();
                        let ps = SYNTAXES.get_or_init(SyntaxSet::load_defaults_newlines);
                        let ts = THEMES.get_or_init(ThemeSet::load_defaults);
                        let syntax_theme = match theme.variant {
                            crate::ui::theme::ThemeVariant::Dark => "base16-ocean.dark",
                            crate::ui::theme::ThemeVariant::Light => "InspiredGitHub",
                        };
                        let width = (max_width as usize).saturating_sub(flow.prefix().width());
                        for line in render_code_block(
                            &text,
                            &lang,
                            theme,
                            ps,
                            &ts.themes[syntax_theme],
                            width,
                        ) {
                            for span in line.spans {
                                flow.push(span);
                            }
                            flow.flush();
                        }
                        flow.separate();
                    }
                }
                TagEnd::Emphasis => italic = italic.saturating_sub(1),
                TagEnd::Strong => bold = bold.saturating_sub(1),
                TagEnd::Strikethrough => strike = strike.saturating_sub(1),
                TagEnd::Link => {
                    if let Some((url, label)) = link.take()
                        && label != url
                        && !url.is_empty()
                    {
                        // Keep destinations visible; terminal URL detection must not guess
                        // a single target for a row containing several source labels.
                        flow.push(Span::styled(
                            format!(" ({url})"),
                            theme.style(SemanticRole::System),
                        ));
                    }
                }
                TagEnd::TableCell => {
                    table_row.push(Line::from(std::mem::take(&mut flow.current)));
                }
                TagEnd::TableHead | TagEnd::TableRow => {
                    if let Some(rows) = &mut table {
                        rows.push(std::mem::take(&mut table_row));
                    }
                }
                TagEnd::Table => {
                    flow.in_table = false;
                    if let Some(rows) = table.take() {
                        let prefix = flow.prefix();
                        let width = (max_width as usize).saturating_sub(prefix.width()).max(1);
                        for line in render_table(rows, theme, width) {
                            let mut spans = vec![Span::raw(prefix.clone())];
                            spans.extend(line.spans);
                            flow.lines.push(Line::from(spans));
                        }
                        flow.separate();
                    }
                }
                _ => {}
            },
            Event::Text(text) => {
                if let Some((_, content)) = &mut code {
                    content.push_str(&text);
                } else {
                    let role = match heading {
                        Some(pulldown_cmark::HeadingLevel::H1) => SemanticRole::Accent,
                        Some(pulldown_cmark::HeadingLevel::H2) => SemanticRole::CanvasFg,
                        Some(_) => SemanticRole::CanvasMuted,
                        None if link.is_some() => SemanticRole::Tool,
                        None if flow.quotes > 0 => SemanticRole::CanvasMuted,
                        None => SemanticRole::CanvasFg,
                    };
                    if let Some((_, label)) = &mut link {
                        label.push_str(&text);
                    }
                    let mut style = theme.style(role);
                    if heading.is_some() {
                        style = style.add_modifier(Modifier::BOLD);
                    }
                    for (active, modifier) in [
                        (bold, Modifier::BOLD),
                        (italic, Modifier::ITALIC),
                        (strike, Modifier::CROSSED_OUT),
                    ] {
                        if active > 0 {
                            style = style.add_modifier(modifier);
                        }
                    }
                    flow.push(Span::styled(text.to_string(), style));
                }
            }
            Event::Code(text) => {
                if let Some((_, label)) = &mut link {
                    label.push_str(&text);
                }
                flow.push(Span::styled(
                    text.to_string(),
                    theme.style_bg(SemanticRole::Tool, SemanticRole::CodeBlockBg),
                ));
            }
            Event::SoftBreak => {
                flow.push(Span::raw(" "));
            }
            Event::HardBreak => flow.flush(),
            Event::Rule => {
                flow.separate();
                flow.push(Span::styled(
                    "─".repeat((max_width as usize).saturating_sub(flow.prefix().width())),
                    theme.style(SemanticRole::CanvasBorder),
                ));
                flow.separate();
            }
            Event::TaskListMarker(checked) => {
                flow.push(Span::styled(
                    if checked { "[x] " } else { "[ ] " },
                    theme.style(SemanticRole::CanvasMuted),
                ));
            }
            _ => {}
        }
    }
    flow.flush();
    while flow.lines.last().is_some_and(|line| line.spans.is_empty()) {
        flow.lines.pop();
    }
    flow.lines
}

#[cfg(feature = "markdown")]
#[derive(Default)]
struct MarkdownFlow {
    lines: Vec<Line<'static>>,
    current: Vec<Span<'static>>,
    indent: usize,
    quotes: usize,
    in_table: bool,
    /// Style of the quote bars in the prefix.
    rule_style: Style,
}

#[cfg(feature = "markdown")]
impl MarkdownFlow {
    fn prefix(&self) -> String {
        format!("{}{}", "▕ ".repeat(self.quotes), " ".repeat(self.indent))
    }

    fn push(&mut self, span: Span<'static>) {
        if self.current.is_empty() && !self.in_table {
            let prefix = self.prefix();
            if !prefix.is_empty() {
                self.current.push(Span::styled(prefix, self.rule_style));
            }
        }
        self.current.push(span);
    }

    fn flush(&mut self) {
        if !self.current.is_empty() {
            self.lines
                .push(Line::from(std::mem::take(&mut self.current)));
        }
    }

    fn separate(&mut self) {
        self.flush();
        if self.lines.last().is_some_and(|line| !line.spans.is_empty()) {
            self.lines.push(Line::default());
        }
    }
}

#[cfg(feature = "markdown")]
fn render_table(rows: Vec<Vec<Line<'static>>>, theme: &Theme, width: usize) -> Vec<Line<'static>> {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    if columns == 0 {
        return Vec::new();
    }
    let separator = || Span::styled(" │ ", theme.style(SemanticRole::CanvasBorder));
    let available = width.saturating_sub((columns - 1) * 3);
    let mut widths: Vec<usize> = (0..columns)
        .map(|column| {
            rows.iter()
                .filter_map(|row| row.get(column))
                .map(Line::width)
                .max()
                .unwrap_or(1)
                .max(1)
        })
        .collect();
    let mut total: usize = widths.iter().sum();
    while total > available && widths.iter().any(|&w| w > 1) {
        let widest = widths.iter().enumerate().max_by_key(|(_, w)| *w).unwrap().0;
        widths[widest] -= 1;
        total -= 1;
    }

    // At very narrow widths, stack labelled cells rather than lose columns.
    if available < columns * 8 {
        let mut lines = Vec::new();
        let headers = &rows[0];
        for row in rows.iter().skip(1) {
            for (column, cell) in row.iter().enumerate() {
                let mut spans = headers.get(column).cloned().unwrap_or_default().spans;
                spans.push(Span::styled(": ", theme.style(SemanticRole::CanvasMuted)));
                spans.extend(cell.spans.clone());
                lines.extend(super::wrap_line(Line::from(spans), width, 0, 2));
            }
            lines.push(Line::default());
        }
        if rows.len() == 1 {
            for header in headers {
                lines.extend(super::wrap_line(header.clone(), width, 0, 0));
            }
        }
        return lines;
    }

    let mut lines = Vec::new();
    for (row_index, row) in rows.into_iter().enumerate() {
        let cells: Vec<_> = (0..columns)
            .map(|column| {
                super::wrap_line(
                    row.get(column).cloned().unwrap_or_default(),
                    widths[column],
                    0,
                    0,
                )
            })
            .collect();
        let height = cells.iter().map(Vec::len).max().unwrap_or(1);
        for y in 0..height {
            let mut spans = Vec::new();
            for (column, cell) in cells.iter().enumerate() {
                if column > 0 {
                    spans.push(separator());
                }
                let line = cell.get(y).cloned().unwrap_or_default();
                let padding = widths[column].saturating_sub(line.width());
                spans.extend(line.spans);
                spans.push(Span::raw(" ".repeat(padding)));
            }
            lines.push(Line::from(spans));
        }
        if row_index == 0 {
            let mut spans = Vec::new();
            for (column, &width) in widths.iter().enumerate() {
                if column > 0 {
                    spans.push(separator());
                }
                spans.push(Span::styled(
                    "─".repeat(width),
                    theme.style(SemanticRole::CanvasBorder),
                ));
            }
            lines.push(Line::from(spans));
        }
    }
    lines
}

#[cfg(feature = "markdown")]
fn render_code_block(
    content: &str,
    lang: &str,
    theme: &Theme,
    ps: &syntect::parsing::SyntaxSet,
    syntect_theme: &syntect::highlighting::Theme,
    width: usize,
) -> Vec<Line<'static>> {
    use syntect::highlighting::{HighlightIterator, HighlightState, Highlighter};
    use syntect::parsing::ParseState;
    use syntect::util::LinesWithEndings;

    let fill = theme
        .style(SemanticRole::CanvasMuted)
        .bg(theme.color(SemanticRole::CodeBlockBg));
    // Rows are padded to the full width so the tint reads as one block.
    let pad = |mut spans: Vec<Span<'static>>| {
        let used: usize = spans.iter().map(Span::width).sum();
        if used < width {
            spans.push(Span::styled(" ".repeat(width - used), fill));
        }
        Line::from(spans)
    };

    // The top row carries the language label at its right edge.
    let label = if lang.is_empty() {
        String::new()
    } else {
        format!(" {lang} ")
    };
    let mut lines = vec![if label.width() < width {
        Line::from(vec![
            Span::styled(" ".repeat(width - label.width()), fill),
            Span::styled(label, fill),
        ])
    } else {
        Line::from(Span::styled(label, fill))
    }];

    // Find syntax definition
    let syntax = ps
        .find_syntax_by_extension(lang)
        .or_else(|| ps.find_syntax_by_name(lang))
        .unwrap_or_else(|| ps.find_syntax_plain_text());

    let highlighter = Highlighter::new(syntect_theme);
    let mut parse_state = ParseState::new(syntax);
    let mut highlight_state =
        HighlightState::new(&highlighter, syntect::parsing::ScopeStack::new());
    let mut highlighted_lines = Vec::new();

    for line in LinesWithEndings::from(content) {
        let ops = parse_state.parse_line(line, ps).unwrap_or_default();
        let iter = HighlightIterator::new(&mut highlight_state, &ops, line, &highlighter);
        let mut spans = Vec::new();

        for (style, text) in iter {
            if text.trim_end().is_empty() && text.ends_with('\n') {
                continue;
            }
            let clean_text = text.trim_end_matches('\n');
            if clean_text.is_empty() {
                continue;
            }
            spans.push(Span::styled(
                clean_text.to_string(),
                syntect_style_to_ratatui(style, theme),
            ));
        }

        let mut indented_spans = vec![Span::styled("  ", fill)];
        indented_spans.extend(spans);
        highlighted_lines.push(pad(indented_spans));
    }

    lines.extend(highlighted_lines);
    lines.push(pad(Vec::new()));
    lines
}

/// Syntax colors on the theme's code background; the syntax theme's own background is
/// ignored so blocks match the surface tint.
#[cfg(feature = "markdown")]
fn syntect_style_to_ratatui(style: SyntectStyle, theme: &Theme) -> Style {
    let fg = Color::Rgb(style.foreground.r, style.foreground.g, style.foreground.b);
    let mut ratatui_style = Style::default()
        .fg(fg)
        .bg(theme.color(SemanticRole::CodeBlockBg));
    if style
        .font_style
        .contains(syntect::highlighting::FontStyle::BOLD)
    {
        ratatui_style = ratatui_style.add_modifier(Modifier::BOLD);
    }
    if style
        .font_style
        .contains(syntect::highlighting::FontStyle::ITALIC)
    {
        ratatui_style = ratatui_style.add_modifier(Modifier::ITALIC);
    }
    if style
        .font_style
        .contains(syntect::highlighting::FontStyle::UNDERLINE)
    {
        ratatui_style = ratatui_style.add_modifier(Modifier::UNDERLINED);
    }
    ratatui_style
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::theme::Theme;
    use std::sync::Arc;

    fn test_theme() -> Arc<Theme> {
        Theme::default_dark()
    }

    #[test]
    fn test_render_mode_from_str() {
        assert_eq!("plain".parse::<RenderMode>(), Ok(RenderMode::Plain));
        assert_eq!("markdown".parse::<RenderMode>(), Ok(RenderMode::Markdown));
        assert_eq!("auto".parse::<RenderMode>(), Ok(RenderMode::Auto));
        assert!("invalid".parse::<RenderMode>().is_err());
    }

    #[test]
    fn only_headings_and_explicit_strong_text_are_bold() {
        let lines = render_markdown(
            "# Heading\n\nNormal **emphasis** normal",
            &test_theme(),
            80,
            RenderMode::Markdown,
        );
        for span in lines.iter().flat_map(|line| &line.spans) {
            assert_eq!(
                span.style.add_modifier.contains(Modifier::BOLD),
                span.content == "emphasis" || span.content == "Heading"
            );
        }
    }

    #[cfg(feature = "markdown")]
    #[test]
    fn test_render_plain_text_fallback() {
        let theme = test_theme();
        let lines = render_markdown("plain text", &theme, 80, RenderMode::Plain);
        assert_eq!(lines.len(), 1);
    }

    #[cfg(feature = "markdown")]
    #[test]
    fn test_render_heading() {
        let theme = test_theme();
        let lines = render_markdown(
            "# Heading 1\n## Heading 2",
            &theme,
            80,
            RenderMode::Markdown,
        );
        assert_eq!(text(&lines), ["Heading 1", "", "Heading 2"]);
        let style = |line: &Line<'_>| line.spans[0].style;
        assert_eq!(style(&lines[0]).fg, Some(theme.color(SemanticRole::Accent)));
        assert_eq!(
            style(&lines[2]).fg,
            Some(theme.color(SemanticRole::CanvasFg))
        );
        let h3 = render_markdown("### Small", &theme, 80, RenderMode::Markdown);
        assert_eq!(
            style(&h3[0]).fg,
            Some(theme.color(SemanticRole::CanvasMuted))
        );
    }

    #[cfg(feature = "markdown")]
    #[test]
    fn test_render_code_block() {
        let theme = test_theme();
        let md = r#"```rust
fn main() {
    println!("hello");
}
```"#;
        let lines = render_markdown(md, &theme, 40, RenderMode::Markdown);
        // Label row, three code rows, bottom padding row.
        assert_eq!(lines.len(), 5);
        let first_line: String = lines[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(first_line.ends_with(" rust "), "{first_line:?}");
        let code_bg = Some(theme.color(SemanticRole::CodeBlockBg));
        for line in &lines {
            assert_eq!(line.width(), 40, "{line:?}");
            assert!(line.spans.iter().all(|s| s.style.bg == code_bg), "{line:?}");
        }
    }

    #[cfg(feature = "markdown")]
    #[test]
    fn code_highlighting_follows_the_theme_variant() {
        let md = "```rust\nfn main() {}\n```";
        let fg = |theme: &Theme| {
            render_markdown(md, theme, 40, RenderMode::Markdown)[1]
                .spans
                .iter()
                .find(|s| s.content.contains("fn"))
                .and_then(|s| s.style.fg)
        };
        assert_ne!(fg(&Theme::default_dark()), fg(&Theme::default_light()));
    }

    #[cfg(feature = "markdown")]
    #[test]
    fn test_render_inline_code() {
        let theme = test_theme();
        let lines = render_markdown("Use `println!` macro", &theme, 80, RenderMode::Markdown);
        let line_text: String = lines[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(line_text.contains("println!"));
        assert!(!line_text.contains('`'));
    }

    #[cfg(feature = "markdown")]
    #[test]
    fn test_render_bold_italic() {
        let theme = test_theme();
        let lines = render_markdown("**bold** and *italic*", &theme, 80, RenderMode::Markdown);
        let line_text: String = lines[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(line_text.contains("bold"));
        assert!(line_text.contains("italic"));
    }

    #[cfg(feature = "markdown")]
    #[test]
    fn test_render_blockquote() {
        let theme = test_theme();
        let lines = render_markdown("> quoted text", &theme, 80, RenderMode::Markdown);
        let line_text: String = lines[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(line_text.contains("▕"));
    }

    #[cfg(feature = "markdown")]
    #[test]
    fn test_render_list() {
        let theme = test_theme();
        let lines = render_markdown("- item 1\n- item 2", &theme, 80, RenderMode::Markdown);
        assert!(lines.len() >= 2);
    }

    #[cfg(feature = "markdown")]
    #[test]
    fn test_render_link() {
        let theme = test_theme();
        let lines = render_markdown(
            "[link](https://example.com)",
            &theme,
            80,
            RenderMode::Markdown,
        );
        let line_text: String = lines[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(line_text.contains("link"));
    }

    #[test]
    fn test_auto_mode_plain_text() {
        let theme = test_theme();
        let lines = render_markdown("just plain text", &theme, 80, RenderMode::Auto);
        assert_eq!(lines.len(), 1);
    }

    fn text(lines: &[Line<'_>]) -> Vec<String> {
        lines.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn paragraphs_headings_lists_and_nested_numbering_keep_their_boundaries() {
        let lines = render_markdown(
            "Intro\ncontinued.\n\n## Heading\n\n- first\n- second\n  1. nested\n  2. next\n\n3. third\n4. fourth\n\nAfter.",
            &test_theme(),
            80,
            RenderMode::Auto,
        );
        assert_eq!(
            text(&lines),
            [
                "Intro continued.",
                "",
                "Heading",
                "",
                "• first",
                "• second",
                "  1. nested",
                "  2. next",
                "",
                "3. third",
                "4. fourth",
                "",
                "After."
            ]
        );
    }

    #[test]
    fn auto_formats_numbered_lists_without_other_markdown_hints() {
        let lines = render_markdown("7. seven\n8. eight", &test_theme(), 80, RenderMode::Auto);
        assert_eq!(text(&lines), ["7. seven", "8. eight"]);
    }

    #[test]
    fn tables_wrap_cells_and_stack_labelled_values_on_narrow_screens() {
        let md = "| Competitor | Strength |\n| --- | --- |\n| Alpha | **Fast** and reliable with long explanations |\n| Beta | Simple |";
        for width in [18, 50, 80] {
            let lines = render_markdown(md, &test_theme(), width, RenderMode::Auto);
            assert!(
                lines.iter().all(|l| l.width() <= width as usize),
                "{lines:?}"
            );
            let shown = text(&lines).join("\n");
            for value in ["Competitor", "Strength", "Alpha", "Beta", "Fast", "Simple"] {
                assert!(shown.contains(value), "{shown}");
            }
            if width == 18 {
                assert!(shown.contains("Competitor: Alpha"), "{shown}");
            } else {
                assert!(shown.contains(" │ "), "{shown}");
                assert!(shown.contains("──"), "{shown}");
                let columns: Vec<_> = lines
                    .iter()
                    .filter(|l| l.to_string().contains('│'))
                    .map(|l| l.to_string().chars().position(|c| c == '│').unwrap())
                    .collect();
                assert!(columns.iter().all(|&column| column == columns[0]));
            }
            assert!(
                lines.iter().flat_map(|l| &l.spans).any(|s| {
                    s.content == "Fast" && s.style.add_modifier.contains(Modifier::BOLD)
                })
            );
        }
    }

    #[test]
    fn adjacent_source_links_expose_separate_targets_without_underlining_the_row() {
        let md = "Sources: [One](https://one.example), [**Two**](https://two.example), and [Three](https://three.example).";
        let lines = render_markdown(md, &test_theme(), 120, RenderMode::Markdown);
        assert_eq!(
            text(&lines),
            [
                "Sources: One (https://one.example), Two (https://two.example), and Three (https://three.example)."
            ]
        );
        assert!(
            lines
                .iter()
                .flat_map(|l| &l.spans)
                .all(|s| { !s.style.add_modifier.contains(Modifier::UNDERLINED) })
        );
        let auto = render_markdown(
            "<https://one.example>",
            &test_theme(),
            80,
            RenderMode::Markdown,
        );
        assert_eq!(text(&auto), ["https://one.example"]);
    }

    #[test]
    fn quote_prefixes_continue_after_inline_formatting_and_hard_breaks() {
        let lines = render_markdown(
            "> **Strong** `code`  \n> next\n\nOutside.",
            &test_theme(),
            80,
            RenderMode::Markdown,
        );
        assert_eq!(text(&lines), ["▕ Strong code", "▕ next", "", "Outside."]);
    }
}
