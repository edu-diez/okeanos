//! Model picker overlay for `/model`: switch the running session to another model of the
//! configured providers (tui-design.md §5.12). Providers are set up with `/provider`.

use super::rect_contains;
use crate::config::Config;
use crate::model::registry::{ProviderKind, ProviderSpec};
use crate::ui::theme::{SemanticRole, Theme};
use ratatui::{
    buffer::Buffer,
    layout::Rect as RRect,
    style::Modifier,
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Widget},
};
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::oneshot;

type Listing = Result<Vec<crate::model::list::ListedModel>, String>;

/// Infer a human-readable label for a provider from its kind and base_url.
/// Falls back to a generic label if no specific provider is recognized.
fn infer_provider_label(kind: &str, _base_url: &str) -> String {
    match kind {
        "anthropic" => "Anthropic".to_string(),
        "openai" => "OpenAI".to_string(),
        "google" => "Google Gemini".to_string(),
        "openai-compatible" => "OpenAI-compatible".to_string(),
        _ => kind.to_string(),
    }
}

pub(super) fn model_list_labels(entries: &[crate::model::list::ListedModel]) -> Vec<String> {
    let mut counts = HashMap::new();
    for entry in entries {
        *counts.entry(entry.display_name()).or_insert(0usize) += 1;
    }
    entries
        .iter()
        .map(|entry| {
            let name = entry.display_name();
            if counts[name] > 1 {
                format!("{name} ({})", entry.id)
            } else {
                name.to_string()
            }
        })
        .collect()
}

/// A configured provider whose models can be listed.
#[derive(Debug, Clone)]
pub struct ModelSource {
    /// Shown next to each model (`[providers.<name>]` name, or the default provider's kind).
    pub label: String,
    /// `Some(name)` for `[providers.<name>]`; models are then selected as `name/<id>`.
    pub prefix: Option<String>,
    pub kind: ProviderKind,
    pub base_url: String,
    pub api_key: String,
    /// Optional SOCKS5 proxy; model listing must use it just like chat traffic does.
    pub socks5_proxy: Option<String>,
    pub listing_fields: Option<std::collections::BTreeMap<String, String>>,
    /// Prefixes that name another provider: a default-provider id starting with one of
    /// these would be routed to that provider, so it can't be selected by bare id.
    reserved: Vec<String>,
}

impl ModelSource {
    /// The providers of `config` that have an API key: the default `[provider]` first,
    /// then `[providers.*]` by name.
    pub fn from_config(config: &Config) -> Vec<ModelSource> {
        let mut reserved: Vec<String> = config.providers.keys().cloned().collect();
        reserved.sort();
        let mut sources = Vec::new();
        if let Some(section) = &config.provider
            && let Some(spec) = ProviderSpec::from_section(section)
        {
            let kind = section.kind.clone().unwrap_or_else(|| "default".into());
            let base_url = section
                .base_url
                .clone()
                .unwrap_or_else(|| spec.kind.default_base_url().to_string());
            // Use user-defined label if available, otherwise infer from base_url
            let label = section
                .label
                .clone()
                .filter(|l| !l.trim().is_empty())
                .unwrap_or_else(|| infer_provider_label(&kind, &base_url));
            sources.push(Self::new(
                label,
                None,
                spec,
                section.listing_fields.clone(),
                reserved.clone(),
            ));
        }
        let mut named: Vec<_> = config.providers.iter().collect();
        named.sort_by_key(|(name, _)| name.as_str());
        for (name, section) in named {
            if let Some(spec) = ProviderSpec::from_section(section) {
                let label = section
                    .label
                    .clone()
                    .filter(|l| !l.trim().is_empty())
                    .unwrap_or_else(|| name.clone());
                sources.push(Self::new(
                    label,
                    Some(name.clone()),
                    spec,
                    section.listing_fields.clone(),
                    Vec::new(),
                ));
            }
        }
        sources
    }

    fn new(
        label: String,
        prefix: Option<String>,
        spec: ProviderSpec,
        listing_fields: Option<std::collections::BTreeMap<String, String>>,
        reserved: Vec<String>,
    ) -> Self {
        Self {
            label,
            prefix,
            kind: spec.kind,
            base_url: spec.base_url,
            api_key: spec.api_key,
            socks5_proxy: spec.socks5_proxy,
            listing_fields,
            reserved,
        }
    }

    /// The `model.name` that selects `id` on this provider, or `None` if it can't be addressed.
    fn model_name(&self, id: &str) -> Option<String> {
        match &self.prefix {
            Some(prefix) => Some(format!("{prefix}/{id}")),
            None => match id.split_once('/') {
                Some((head, _)) if self.reserved.iter().any(|r| r == head) => None,
                _ => Some(id.to_string()),
            },
        }
    }

    pub(super) fn cached_display_name(&self, name: &str) -> Option<String> {
        crate::model::list::cached_listing(&self.base_url)?
            .into_iter()
            .find(|entry| self.model_name(&entry.id).as_deref() == Some(name))
            .map(|entry| entry.display_name().to_string())
    }
}

#[derive(Debug)]
enum Fetch {
    Loading(oneshot::Receiver<Listing>),
    Loaded(Vec<crate::model::list::ListedModel>),
    Failed(String),
}

#[derive(Debug)]
struct SourceState {
    source: ModelSource,
    fetch: Fetch,
}

/// One selectable row.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Choice {
    provider: String,
    id: String,
    display_name: String,
    /// Value for `model.name`.
    name: String,
}

impl Choice {
    fn text(&self) -> String {
        format!("{} {} {}", self.provider, self.display_name, self.id)
    }
}

/// Model picker state.
#[derive(Debug)]
pub struct ModelPicker {
    theme: Arc<Theme>,
    visible: bool,
    sources: Vec<SourceState>,
    choices: Vec<Choice>,
    query: String,
    /// Highlighted position in the filtered list.
    highlight: usize,
    /// `model.name` of the running model, marked in the list.
    current: String,
    selection: Option<String>,
    inner_area: Cell<RRect>,
    /// `(first screen row, first visible position, rows shown)` of the list from the last render.
    list_hit: Cell<(u16, usize, usize)>,
}

impl ModelPicker {
    pub fn new(theme: Arc<Theme>) -> Self {
        Self {
            theme,
            visible: false,
            sources: Vec::new(),
            choices: Vec::new(),
            query: String::new(),
            highlight: 0,
            current: String::new(),
            selection: None,
            inner_area: Cell::new(RRect::default()),
            list_hit: Cell::new((0, 0, 0)),
        }
    }

    pub fn set_theme(&mut self, theme: Arc<Theme>) {
        self.theme = theme;
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub fn hide(&mut self) {
        self.visible = false;
        self.sources.clear();
        self.choices.clear();
    }

    /// Open the picker and start listing every source's models in the background.
    pub fn show(&mut self, sources: Vec<ModelSource>, current: &str) {
        self.visible = true;
        self.query.clear();
        self.highlight = 0;
        self.current = current.to_string();
        self.selection = None;
        let runtime = tokio::runtime::Handle::try_current().ok();
        self.sources = sources
            .into_iter()
            .map(|source| {
                let fetch = match &runtime {
                    Some(rt) => {
                        let (tx, rx) = oneshot::channel();
                        let (kind, url, key, proxy, fields) = (
                            source.kind,
                            source.base_url.clone(),
                            source.api_key.clone(),
                            source.socks5_proxy.clone(),
                            source.listing_fields.clone(),
                        );
                        rt.spawn(async move {
                            let _ = tx.send(
                                crate::model::list::list_model_entries_with_proxy(
                                    kind,
                                    &url,
                                    &key,
                                    proxy.as_deref(),
                                    fields.as_ref(),
                                )
                                .await,
                            );
                        });
                        Fetch::Loading(rx)
                    }
                    None => Fetch::Failed("no async runtime".to_string()),
                };
                SourceState { source, fetch }
            })
            .collect();
        self.rebuild();
    }

    /// Pick up finished listings. Call once per frame.
    pub fn poll(&mut self) {
        let mut changed = false;
        for state in &mut self.sources {
            if let Fetch::Loading(rx) = &mut state.fetch {
                let done = match rx.try_recv() {
                    Ok(Ok(ids)) => Some(Fetch::Loaded(ids)),
                    Ok(Err(e)) => Some(Fetch::Failed(e)),
                    Err(oneshot::error::TryRecvError::Empty) => None,
                    Err(oneshot::error::TryRecvError::Closed) => {
                        Some(Fetch::Failed("the request was cancelled".to_string()))
                    }
                };
                if let Some(done) = done {
                    state.fetch = done;
                    changed = true;
                }
            }
        }
        if changed {
            self.rebuild();
        }
    }

    /// Take the `model.name` the user picked since the last call.
    pub fn take_selection(&mut self) -> Option<String> {
        self.selection.take()
    }

    fn rebuild(&mut self) {
        self.choices = self
            .sources
            .iter()
            .flat_map(|s| match &s.fetch {
                Fetch::Loaded(entries) => entries
                    .iter()
                    .zip(model_list_labels(entries))
                    .filter_map(|(entry, display_name)| {
                        Some(Choice {
                            provider: s.source.label.clone(),
                            id: entry.id.clone(),
                            display_name,
                            name: s.source.model_name(&entry.id)?,
                        })
                    })
                    .collect(),
                _ => Vec::new(),
            })
            .collect();
        self.highlight = self.highlight.min(self.matches().len().saturating_sub(1));
    }

    /// Positions in `choices` matching the query.
    fn matches(&self) -> Vec<usize> {
        let texts: Vec<String> = self.choices.iter().map(Choice::text).collect();
        crate::model::list::filter_models(&texts, &self.query)
    }

    fn move_highlight(&mut self, delta: isize) {
        let count = self.matches().len();
        if count > 0 {
            self.highlight =
                (self.highlight as isize + delta).clamp(0, count as isize - 1) as usize;
        }
    }

    fn accept(&mut self) {
        let matches = self.matches();
        if let Some(&i) = matches.get(self.highlight) {
            self.selection = Some(self.choices[i].name.clone());
            self.hide();
        }
    }

    /// Handle a key while visible. Always consumes it.
    pub fn handle_key(&mut self, key: crossterm::event::KeyEvent) -> bool {
        use crossterm::event::{KeyCode, KeyModifiers};
        if !self.visible {
            return false;
        }
        match key.code {
            KeyCode::Esc => self.hide(),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => self.hide(),
            KeyCode::Enter => self.accept(),
            KeyCode::Up => self.move_highlight(-1),
            KeyCode::Down => self.move_highlight(1),
            KeyCode::PageUp => self.move_highlight(-10),
            KeyCode::PageDown => self.move_highlight(10),
            KeyCode::Backspace => {
                self.query.pop();
                self.highlight = 0;
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.query.push(c);
                self.highlight = 0;
            }
            _ => {}
        }
        true
    }

    /// Paste into the filter (first line only).
    pub fn paste(&mut self, text: &str) {
        self.query.extend(
            text.lines()
                .next()
                .unwrap_or("")
                .chars()
                .filter(|c| !c.is_control()),
        );
        self.highlight = 0;
    }

    /// Wheel moves the highlight, a click on a row picks it, a click outside closes.
    pub fn handle_mouse(&mut self, mouse: crossterm::event::MouseEvent) -> bool {
        use crossterm::event::{MouseButton, MouseEventKind};
        if !self.visible {
            return false;
        }
        match mouse.kind {
            MouseEventKind::ScrollUp => self.move_highlight(-super::WHEEL_LINES),
            MouseEventKind::ScrollDown => self.move_highlight(super::WHEEL_LINES),
            MouseEventKind::Down(MouseButton::Left) => {
                let (top, offset, shown) = self.list_hit.get();
                let inner = self.inner_area.get();
                if rect_contains(inner, mouse.column, mouse.row) {
                    if mouse.row >= top && ((mouse.row - top) as usize) < shown {
                        self.highlight = offset + (mouse.row - top) as usize;
                        self.accept();
                    }
                } else {
                    self.hide();
                }
            }
            _ => {}
        }
        true
    }

    pub fn render(&self, area: RRect, buf: &mut Buffer) {
        if !self.visible {
            return;
        }
        Clear.render(area, buf);

        let width = (area.width as f32 * 0.7).clamp(50.0, 100.0) as u16;
        let height = 20u16.min(area.height);
        let x = area.x + area.width.saturating_sub(width) / 2;
        let y = area.y + area.height.saturating_sub(height) / 2;
        let panel = RRect::new(x, y, width.min(area.width), height);
        let inner = RRect::new(
            panel.x + 1,
            panel.y + 1,
            panel.width.saturating_sub(2),
            panel.height.saturating_sub(2),
        );
        Block::default()
            .title(" Switch model ")
            .borders(Borders::ALL)
            .border_style(
                self.theme
                    .style(SemanticRole::Tool)
                    .add_modifier(Modifier::BOLD),
            )
            .style(
                self.theme
                    .style_bg(SemanticRole::CanvasFg, SemanticRole::CanvasBg),
            )
            .render(panel, buf);
        self.inner_area.set(inner);

        let muted = self.theme.style(SemanticRole::CanvasMuted);
        let warn = self.theme.style(SemanticRole::Warn);
        let mut lines = vec![
            Line::from(Span::styled(
                "↑/↓ choose · Enter switch · Esc cancel · type to filter",
                muted,
            )),
            Line::from(Span::styled(
                "This session only. Add providers with /provider.",
                muted,
            )),
            Line::from(Span::styled(
                format!("> {}", self.query),
                self.theme.style(SemanticRole::CanvasFg),
            )),
        ];
        if self.sources.is_empty() {
            lines.push(Line::from(Span::styled(
                "No provider with an API key is configured. Use /provider.",
                warn,
            )));
        }
        for s in &self.sources {
            match &s.fetch {
                Fetch::Loading(_) => lines.push(Line::from(Span::styled(
                    format!("Fetching models from {}…", s.source.label),
                    muted,
                ))),
                Fetch::Failed(e) => lines.push(Line::from(Span::styled(
                    format!("{}: couldn't list models: {e}", s.source.label),
                    warn,
                ))),
                Fetch::Loaded(_) => {}
            }
        }

        let matches = self.matches();
        let rows = (inner.height as usize)
            .saturating_sub(lines.len() + 1)
            .max(1);
        let offset = self.highlight.saturating_sub(rows - 1);
        let shown = matches.len().saturating_sub(offset).min(rows);
        self.list_hit
            .set((inner.y + lines.len() as u16, offset, shown));
        if matches.is_empty() && !self.choices.is_empty() {
            lines.push(Line::from(Span::styled("No model matches.", muted)));
        }
        for (pos, &i) in matches.iter().enumerate().skip(offset).take(rows) {
            let c = &self.choices[i];
            let selected = pos == self.highlight;
            let style = if selected {
                self.theme
                    .style(SemanticRole::Tool)
                    .add_modifier(Modifier::BOLD)
            } else {
                self.theme.style(SemanticRole::CanvasFg)
            };
            let marker = if c.name == self.current {
                " (current)"
            } else {
                ""
            };
            lines.push(Line::from(vec![
                Span::styled(if selected { "▸ " } else { "  " }, style),
                Span::styled(format!("{} · ", c.provider), muted),
                Span::styled(c.display_name.clone(), style),
                Span::styled(marker, muted),
            ]));
        }
        Paragraph::new(lines)
            .style(self.theme.style(SemanticRole::CanvasBg))
            .render(inner, buf);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    #[test]
    fn model_sources_carry_each_provider_proxy() {
        let config: Config = toml::from_str(
            r#"
[provider]
api_key = "default"
socks5_proxy = "socks5://default.proxy:1080"

[providers.work]
api_key = "work"
socks5_proxy = "socks5h://work.proxy:1080"

[providers.direct]
api_key = "direct"
"#,
        )
        .unwrap();
        let sources = ModelSource::from_config(&config);
        let proxy_of = |prefix: Option<&str>| {
            sources
                .iter()
                .find(|s| s.prefix.as_deref() == prefix)
                .unwrap_or_else(|| panic!("no source for {prefix:?}"))
                .socks5_proxy
                .clone()
        };
        assert_eq!(
            proxy_of(None).as_deref(),
            Some("socks5://default.proxy:1080")
        );
        assert_eq!(
            proxy_of(Some("work")).as_deref(),
            Some("socks5h://work.proxy:1080")
        );
        assert_eq!(proxy_of(Some("direct")), None);
    }

    fn picker_with(
        sources: Vec<(&str, Option<&str>, Vec<&str>)>,
        reserved: &[&str],
    ) -> ModelPicker {
        let mut picker = ModelPicker::new(Theme::default_dark());
        picker.visible = true;
        picker.sources = sources
            .into_iter()
            .map(|(label, prefix, ids)| SourceState {
                source: ModelSource {
                    label: label.to_string(),
                    prefix: prefix.map(str::to_string),
                    kind: ProviderKind::OpenAICompatible,
                    base_url: String::new(),
                    api_key: String::new(),
                    socks5_proxy: None,
                    listing_fields: None,
                    reserved: reserved.iter().map(|r| r.to_string()).collect(),
                },
                fetch: Fetch::Loaded(
                    ids.into_iter()
                        .map(|id| crate::model::list::ListedModel {
                            id: id.to_string(),
                            ..Default::default()
                        })
                        .collect(),
                ),
            })
            .collect();
        picker.rebuild();
        picker
    }

    fn press(picker: &mut ModelPicker, code: KeyCode) {
        picker.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    #[test]
    fn named_providers_are_prefixed_and_default_ids_stay_bare() {
        let mut picker = picker_with(
            vec![
                ("openrouter", None, vec!["gpt-4o", "anthropic/claude-x"]),
                ("anthropic", Some("anthropic"), vec!["claude-y"]),
            ],
            &["anthropic"],
        );
        // `anthropic/claude-x` on the default provider would be routed to `[providers.anthropic]`.
        let names: Vec<_> = picker.choices.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["gpt-4o", "anthropic/claude-y"]);

        for c in "claude".chars() {
            press(&mut picker, KeyCode::Char(c));
        }
        press(&mut picker, KeyCode::Enter);
        assert_eq!(
            picker.take_selection().as_deref(),
            Some("anthropic/claude-y")
        );
        assert!(!picker.is_visible());
    }

    #[test]
    fn arrows_move_and_esc_selects_nothing() {
        let mut picker = picker_with(vec![("p", None, vec!["a", "b", "c"])], &[]);
        press(&mut picker, KeyCode::Down);
        press(&mut picker, KeyCode::Down);
        press(&mut picker, KeyCode::Down);
        press(&mut picker, KeyCode::Enter);
        assert_eq!(picker.take_selection().as_deref(), Some("c"));

        let mut picker = picker_with(vec![("p", None, vec!["a"])], &[]);
        press(&mut picker, KeyCode::Esc);
        assert_eq!(picker.take_selection(), None);
        assert!(!picker.is_visible());
    }

    #[test]
    fn friendly_names_render_and_filter_but_selection_keeps_provider_routing() {
        for (width, height) in [(80, 24), (120, 40)] {
            let mut picker = picker_with(
                vec![
                    ("first", Some("first"), vec!["opaque-id"]),
                    ("second", Some("second"), vec!["opaque-id"]),
                ],
                &[],
            );
            for (source, name) in picker
                .sources
                .iter_mut()
                .zip(["Friendly Chat", "Other Chat"])
            {
                if let Fetch::Loaded(entries) = &mut source.fetch {
                    entries[0].name = Some(name.into());
                }
            }
            picker.rebuild();
            let area = RRect::new(0, 0, width, height);
            let mut buf = Buffer::empty(area);
            picker.render(area, &mut buf);
            let text: String = buf.content().iter().map(|cell| cell.symbol()).collect();
            assert!(text.contains("Friendly Chat"));
            assert!(text.contains("Other Chat"));
            assert!(!text.contains("opaque-id"));
            picker.paste("second opaque-id");
            assert_eq!(picker.matches(), [1]);
            picker.query.clear();
            picker.paste("friendly chat");
            assert_eq!(picker.matches(), [0]);
            press(&mut picker, KeyCode::Enter);
            assert_eq!(picker.take_selection().as_deref(), Some("first/opaque-id"));
        }
    }

    #[test]
    fn duplicate_model_names_show_alias_ids_only_within_the_same_provider() {
        for (width, height) in [(80, 24), (120, 40)] {
            let mut picker = picker_with(
                vec![
                    (
                        "p",
                        Some("p"),
                        vec![
                            "alias-a", "alias-b", "alias-c", "alias-d", "unique", "raw-id",
                        ],
                    ),
                    ("q", Some("q"), vec!["alias-e"]),
                ],
                &[],
            );
            for source in &mut picker.sources {
                if let Fetch::Loaded(entries) = &mut source.fetch {
                    for entry in entries {
                        entry.name = match entry.id.as_str() {
                            "unique" => Some("Unique Chat".into()),
                            "raw-id" => None,
                            _ => Some("Shared Chat (provisioned)".into()),
                        };
                    }
                }
            }
            picker.rebuild();
            let area = RRect::new(0, 0, width, height);
            let mut buf = Buffer::empty(area);
            picker.render(area, &mut buf);
            let text: String = buf.content().iter().map(|cell| cell.symbol()).collect();
            for id in ["alias-a", "alias-b", "alias-c", "alias-d"] {
                assert!(text.contains(&format!("Shared Chat (provisioned) ({id})")));
            }
            assert!(text.contains("Unique Chat"));
            assert!(!text.contains("Unique Chat (unique)"));
            assert!(text.contains("raw-id"));
            assert!(!text.contains("raw-id (raw-id)"));
            assert!(!text.contains("Shared Chat (provisioned) (alias-e)"));

            picker.paste("p alias-b");
            assert_eq!(picker.matches(), [1]);
            let mut buf = Buffer::empty(area);
            picker.render(area, &mut buf);
            let text: String = buf.content().iter().map(|cell| cell.symbol()).collect();
            assert!(text.contains("Shared Chat (provisioned) (alias-b)"));
            press(&mut picker, KeyCode::Enter);
            assert_eq!(picker.take_selection().as_deref(), Some("p/alias-b"));
        }
    }

    #[cfg(feature = "config-file")]
    #[test]
    fn source_list_comes_from_providers_with_keys_only() {
        let config: Config = toml::from_str(
            r#"
[provider]
kind = "openai"
api_key = "k1"

[providers.local]
kind = "ollama"

[providers.anthropic]
kind = "anthropic"
api_key = "k2"
"#,
        )
        .unwrap();
        let sources = ModelSource::from_config(&config);
        let labels: Vec<_> = sources.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(labels, ["OpenAI", "anthropic"]);
    }
}
