//! Configuration modal component — stepper form for in-TUI provider setup.
//!
//! Per tui-design.md §5.11: centered overlay (~70% width, max 100 cols). Stepper flow:
//! Step 1: Provider kind → Step 2: Base URL → Step 3: API key → optional SOCKS5 proxy →
//! Step 5: Model → Step 6: Confirm & write. Writes the user config on save.

use super::{
    ellipsize,
    overlay::{self, Tone},
    wrap_line,
};
use crate::events::ConfigModalAction;
use crate::ui::theme::{SemanticRole, Theme};
use ratatui::{
    buffer::Buffer,
    layout::{Alignment, Rect as RRect},
    style::Modifier,
    text::{Line, Span},
    widgets::{Paragraph, Widget},
};
use std::path::PathBuf;
use std::sync::Arc;

/// Provider kind options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKind {
    OpenRouter,
    OpenAICompatible,
    Ollama,
    Anthropic,
    OpenAI,
    Google,
}

impl ProviderKind {
    pub fn all() -> [ProviderKind; 6] {
        [
            ProviderKind::OpenRouter,
            ProviderKind::OpenAICompatible,
            ProviderKind::Ollama,
            ProviderKind::Anthropic,
            ProviderKind::OpenAI,
            ProviderKind::Google,
        ]
    }

    pub fn label(&self) -> &'static str {
        match self {
            ProviderKind::OpenRouter => "OpenRouter (OpenAI-compatible)",
            ProviderKind::OpenAICompatible => "Custom OpenAI-compatible",
            ProviderKind::Ollama => "Ollama (local)",
            ProviderKind::Anthropic => "Anthropic",
            ProviderKind::OpenAI => "OpenAI",
            ProviderKind::Google => "Google Gemini",
        }
    }

    /// Value written to `provider.kind` in okeanos.toml.
    pub fn config_kind(&self) -> &'static str {
        match self {
            ProviderKind::Anthropic => "anthropic",
            ProviderKind::OpenAI => "openai",
            ProviderKind::Google => "google",
            _ => "openai-compatible",
        }
    }

    pub fn default_base_url(&self) -> &'static str {
        match self {
            ProviderKind::OpenRouter => "https://openrouter.ai/api/v1",
            ProviderKind::OpenAICompatible => "https://api.openai.com/v1",
            ProviderKind::Ollama => "http://localhost:11434/v1",
            ProviderKind::Anthropic => crate::model::ANTHROPIC_DEFAULT_BASE_URL,
            ProviderKind::OpenAI => crate::model::OPENAI_DEFAULT_BASE_URL,
            ProviderKind::Google => crate::model::GOOGLE_DEFAULT_BASE_URL,
        }
    }

    pub fn requires_api_key(&self) -> bool {
        !matches!(self, ProviderKind::Ollama)
    }
}

impl std::fmt::Display for ProviderKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

/// Configuration form data collected across the stepper.
#[derive(Debug, Clone, Default)]
pub struct ConfigFormData {
    pub provider_kind: Option<ProviderKind>,
    pub base_url: String,
    pub api_key: String,
    /// Optional SOCKS5/SOCKS5h proxy used only for this provider's API traffic.
    pub socks5_proxy: String,
    /// Optional user-assigned label for openai-compatible providers (shown in model picker).
    pub provider_label: String,
    pub model: String,
    /// Thinking level chosen on the confirm step; `None` is the model's default.
    pub reasoning: Option<String>,
}

impl ConfigFormData {
    fn provider_name(&self) -> &str {
        let label = self.provider_label.trim();
        if label.is_empty() {
            self.provider_kind
                .unwrap_or(ProviderKind::OpenRouter)
                .config_kind()
        } else {
            label
        }
    }

    pub(crate) fn model_name(&self) -> String {
        format!("{}/{}", self.provider_name(), self.model.trim())
    }
}

/// Current step in the stepper (1-indexed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigStep {
    Provider = 1,
    BaseUrl = 2,
    ApiKey = 3,
    Socks5Proxy = 4,
    ProviderLabel = 5,
    Model = 6,
    Confirm = 7,
    /// Lists all currently configured providers.
    ConfiguredProviders = 8,
}

impl ConfigStep {
    pub fn as_u8(self) -> u8 {
        self as u8
    }

    pub fn title(self) -> &'static str {
        match self {
            ConfigStep::Provider => "Step 1/7 — Provider",
            ConfigStep::BaseUrl => "Step 2/7 — Base URL",
            ConfigStep::ApiKey => "Step 3/7 — API Key",
            ConfigStep::Socks5Proxy => "Step 4/7 — SOCKS5 Proxy",
            ConfigStep::ProviderLabel => "Step 5/7 — Provider Label",
            ConfigStep::Model => "Step 6/7 — Model",
            ConfigStep::Confirm => "Step 7/7 — Confirm & Save",
            ConfigStep::ConfiguredProviders => "Configured Providers",
        }
    }
}

/// Information about a configured provider, for display in the provider list.
#[derive(Debug, Clone)]
pub struct ConfiguredProviderInfo {
    /// Section name under `[providers.*]`.
    pub name: String,
    pub kind: String,
    pub base_url: String,
    pub has_api_key: bool,
    pub label: Option<String>,
}

/// Modal result returned to the caller after the modal closes.
#[derive(Debug, Clone)]
pub enum ConfigModalResult {
    /// User completed the form and config was saved.
    Saved { path: PathBuf, data: ConfigFormData },
    /// User removed a configured provider from the config file.
    ProviderRemoved { path: PathBuf, name: String },
    /// User cancelled/aborted the configuration.
    Cancelled,
}

/// The provider's model list, as fetched for the Model step.
#[derive(Debug)]
enum ModelList {
    /// Nothing requested yet.
    Idle,
    Loading,
    Loaded(Vec<crate::model::list::ListedModel>),
    Failed(String),
}

/// Configuration modal state.
pub struct ConfigModal {
    theme: Arc<Theme>,
    reduced_motion: bool,
    visible: bool,
    step: ConfigStep,
    form: ConfigFormData,
    provider_selected: usize, // index into ProviderKind::all()
    api_key_masked: bool,
    cursor: usize,
    /// Why the last save failed, shown on the confirm step.
    error: Option<String>,
    result_tx: Option<tokio::sync::mpsc::Sender<ConfigModalResult>>,
    inner_area: std::cell::Cell<RRect>,
    models: ModelList,
    models_rx: Option<
        tokio::sync::oneshot::Receiver<Result<Vec<crate::model::list::ListedModel>, String>>,
    >,
    /// Provider/URL/key the current `models` were requested for, to avoid refetching.
    models_for: Option<String>,
    /// Highlighted row in the filtered list; `None` means "use what is typed".
    model_highlight: Option<usize>,
    /// `(first screen row, first visible list position, rows shown)` of the model list
    /// from the last render, for mouse hit-testing.
    model_list_hit: std::cell::Cell<(u16, usize, usize)>,
    /// All configured providers, for the view step.
    configured_providers: Vec<ConfiguredProviderInfo>,
    /// Highlighted row in the configured providers list.
    provider_highlight: usize,
    provider_list_hit: std::cell::Cell<(u16, usize, usize)>,
    /// Loader for configured providers (called when entering the view step).
    providers_loader: Option<Arc<dyn Fn() -> Vec<ConfiguredProviderInfo> + Send + Sync>>,
}

impl ConfigModal {
    /// First provider row offset inside the modal body (hint, blank, heading, blank).
    const PROVIDER_ROWS_OFFSET: u16 = 4;

    /// Handle a mouse event. On the provider and model steps the wheel moves the
    /// selection and a left click on a row picks it and continues.
    pub fn handle_mouse(&mut self, mouse: crossterm::event::MouseEvent) -> bool {
        use crossterm::event::{MouseButton, MouseEventKind};
        if !self.visible {
            return false;
        }
        let inner = self.inner_area.get();
        let in_x = mouse.column >= inner.x && mouse.column < inner.x + inner.width;
        match (self.step, mouse.kind) {
            (ConfigStep::Provider, MouseEventKind::ScrollUp) => {
                self.provider_selected = self.provider_selected.saturating_sub(1);
            }
            (ConfigStep::Provider, MouseEventKind::ScrollDown) => {
                self.provider_selected =
                    (self.provider_selected + 1).min(ProviderKind::all().len() - 1);
            }
            (ConfigStep::Provider, MouseEventKind::Down(MouseButton::Left)) => {
                let first = inner.y + Self::PROVIDER_ROWS_OFFSET;
                if in_x && mouse.row >= first {
                    let idx = (mouse.row - first) as usize;
                    if idx < ProviderKind::all().len() {
                        self.provider_selected = idx;
                        self.next_step();
                    }
                }
            }
            (ConfigStep::Model, MouseEventKind::ScrollUp) => self.move_model_highlight(-3),
            (ConfigStep::Model, MouseEventKind::ScrollDown) => self.move_model_highlight(3),
            (ConfigStep::ConfiguredProviders, MouseEventKind::ScrollUp) => {
                self.move_provider_highlight(-1);
            }
            (ConfigStep::ConfiguredProviders, MouseEventKind::ScrollDown) => {
                self.move_provider_highlight(1);
            }
            (ConfigStep::ConfiguredProviders, MouseEventKind::Down(MouseButton::Left)) => {
                let (top, offset, shown) = self.provider_list_hit.get();
                if in_x && mouse.row >= top && usize::from(mouse.row - top) < shown {
                    self.provider_highlight = offset + usize::from(mouse.row - top);
                }
            }
            (ConfigStep::Model, MouseEventKind::Down(MouseButton::Left)) => {
                let (top, offset, shown) = self.model_list_hit.get();
                if in_x && mouse.row >= top && ((mouse.row - top) as usize) < shown {
                    self.model_highlight = Some(offset + (mouse.row - top) as usize);
                    self.accept_highlighted_model();
                    self.next_step();
                } else if in_x && mouse.row == inner.y + 4 {
                    // Click on the model text field to position the cursor.
                    self.cursor = self.cursor_position_at(mouse.column, inner);
                }
            }
            // Click on a text field to position the cursor.
            (
                ConfigStep::BaseUrl
                | ConfigStep::ApiKey
                | ConfigStep::Socks5Proxy
                | ConfigStep::ProviderLabel,
                MouseEventKind::Down(MouseButton::Left),
            ) if in_x && mouse.row == inner.y + 4 => {
                self.cursor = self.cursor_position_at(mouse.column, inner);
            }
            // Click on a text field to position the cursor.
            (
                ConfigStep::BaseUrl
                | ConfigStep::ApiKey
                | ConfigStep::Socks5Proxy
                | ConfigStep::ProviderLabel,
                MouseEventKind::Down(MouseButton::Left),
            ) if in_x && mouse.row == inner.y + 4 => {
                self.cursor = self.cursor_position_at(mouse.column, inner);
            }
            _ => {}
        }
        true
    }

    /// Map a mouse column to a text-field cursor position within the rendered field.
    fn cursor_position_at(&self, column: u16, inner: RRect) -> usize {
        let field_x = inner.x + 2; // "> " prefix
        if column < field_x {
            return 0;
        }
        let offset = (column - field_x) as usize;
        // Approximate: each visible char is one column. Clamp to the current field text.
        let text = match self.step {
            ConfigStep::BaseUrl => &self.form.base_url,
            ConfigStep::ApiKey => &self.form.api_key,
            ConfigStep::Socks5Proxy => &self.form.socks5_proxy,
            ConfigStep::ProviderLabel => &self.form.provider_label,
            ConfigStep::Model => &self.form.model,
            _ => "",
        };
        offset.min(text.len())
    }

    pub fn new(theme: Arc<Theme>) -> Self {
        let reduced_motion = theme.reduced_motion.enabled;
        Self {
            theme,
            reduced_motion,
            visible: false,
            step: ConfigStep::Provider,
            form: ConfigFormData::default(),
            provider_selected: 0,
            api_key_masked: true,
            cursor: 0,
            error: None,
            result_tx: None,
            inner_area: std::cell::Cell::new(RRect::default()),
            models: ModelList::Idle,
            models_rx: None,
            models_for: None,
            model_highlight: None,
            model_list_hit: std::cell::Cell::new((0, 0, 0)),
            configured_providers: Vec::new(),
            provider_highlight: 0,
            provider_list_hit: std::cell::Cell::new((0, 0, 0)),
            providers_loader: None,
        }
    }

    /// Ask the provider for its model list (once per provider/URL/key/proxy, unless `force`).
    /// The result arrives later through [`ConfigModal::poll_models`].
    fn start_model_fetch(&mut self, force: bool) {
        let Some(kind) = self.form.provider_kind else {
            return;
        };
        let base_url = self.form.base_url.trim().to_string();
        let signature = format!(
            "{kind:?}|{base_url}|{}|{}",
            self.form.api_key,
            self.form.socks5_proxy.trim()
        );
        if !force && self.models_for.as_deref() == Some(signature.as_str()) {
            return;
        }
        self.models_for = Some(signature);
        self.models_rx = None;
        self.model_highlight = None;

        // `{env:VAR}` / `{file:path}` references are resolved here, as the app would.
        let api_key = match crate::config::resolve_secret(self.form.api_key.trim()) {
            Ok(key) => key,
            Err(e) => {
                self.models = ModelList::Failed(e);
                return;
            }
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            self.models = ModelList::Failed("no async runtime".to_string());
            return;
        };
        let proxy = self.form.socks5_proxy.trim().to_string();
        let wire = crate::model::registry::ProviderKind::parse(Some(kind.config_kind()));
        let (tx, rx) = tokio::sync::oneshot::channel();
        runtime.spawn(async move {
            let _ = tx.send(
                crate::model::list::list_model_entries_with_proxy(
                    wire,
                    &base_url,
                    &api_key,
                    (!proxy.is_empty()).then_some(proxy.as_str()),
                    None,
                )
                .await,
            );
        });
        self.models = ModelList::Loading;
        self.models_rx = Some(rx);
    }

    /// Pick up a finished model-list request. Call once per frame.
    pub fn poll_models(&mut self) {
        use tokio::sync::oneshot::error::TryRecvError;
        let Some(rx) = self.models_rx.as_mut() else {
            return;
        };
        match rx.try_recv() {
            Ok(result) => {
                self.models = match result {
                    Ok(entries) => ModelList::Loaded(entries),
                    Err(e) => ModelList::Failed(e),
                };
                self.models_rx = None;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Closed) => {
                self.models = ModelList::Failed("the request was cancelled".to_string());
                self.models_rx = None;
            }
        }
    }

    /// Positions in the loaded list that match what is typed in the model field.
    fn filtered_models(&self) -> Vec<usize> {
        match &self.models {
            ModelList::Loaded(entries) => {
                let ids: Vec<String> = entries
                    .iter()
                    .map(|entry| format!("{} {}", entry.display_name(), entry.id))
                    .collect();
                crate::model::list::filter_models(&ids, &self.form.model)
            }
            _ => Vec::new(),
        }
    }

    fn selected_listing(&self) -> Option<&crate::model::list::ListedModel> {
        let ModelList::Loaded(entries) = &self.models else {
            return None;
        };
        entries
            .iter()
            .find(|entry| entry.id.eq_ignore_ascii_case(self.form.model.trim()))
    }

    /// Thinking levels the provider lists for the selected model (empty when unknown).
    fn reasoning_levels(&self) -> &[String] {
        self.selected_listing()
            .and_then(|entry| entry.reasoning_levels.as_deref())
            .unwrap_or_default()
    }

    /// The chosen level if the selected model still accepts it.
    fn chosen_reasoning(&self) -> Option<&str> {
        self.form
            .reasoning
            .as_deref()
            .filter(|level| self.reasoning_levels().iter().any(|l| l == level))
    }

    /// Cycle `default` → levels → `default` on the confirm step.
    fn cycle_reasoning(&mut self, forward: bool) {
        let levels = self.reasoning_levels().to_vec();
        if levels.is_empty() {
            return;
        }
        let options: Vec<Option<String>> = std::iter::once(None)
            .chain(levels.into_iter().map(Some))
            .collect();
        let current = self.chosen_reasoning().map(str::to_string);
        let index = options.iter().position(|o| *o == current).unwrap_or(0);
        let next = if forward {
            (index + 1) % options.len()
        } else {
            (index + options.len() - 1) % options.len()
        };
        self.form.reasoning = options[next].clone();
    }

    fn model_is_capable(&self) -> bool {
        crate::config::is_known_model(self.form.model.trim())
            || self
                .selected_listing()
                .is_some_and(|entry| entry.context.is_some() && entry.tool_calling.is_some())
    }

    /// Move the highlight by `delta` rows. Moving up from the first row returns to
    /// the typed text (no highlight).
    fn move_model_highlight(&mut self, delta: isize) {
        let count = self.filtered_models().len();
        if count == 0 {
            self.model_highlight = None;
            return;
        }
        let next = match self.model_highlight {
            None if delta > 0 => Some((delta as usize - 1).min(count - 1)),
            None => None,
            Some(h) => {
                let moved = h as isize + delta;
                (moved >= 0).then(|| (moved as usize).min(count - 1))
            }
        };
        self.model_highlight = next;
    }

    /// Copy the highlighted list entry into the model field.
    fn accept_highlighted_model(&mut self) {
        if let (ModelList::Loaded(entries), Some(h)) = (&self.models, self.model_highlight)
            && let Some(&i) = self.filtered_models().get(h)
        {
            self.form.model = entries[i].id.clone();
            self.cursor = self.form.model.chars().count();
        }
        self.model_highlight = None;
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

    /// Set the result channel sender so the modal can report completion.
    pub fn set_result_tx(&mut self, tx: tokio::sync::mpsc::Sender<ConfigModalResult>) {
        self.result_tx = Some(tx);
    }

    /// Set a loader that returns all configured providers.
    pub fn set_providers_loader(
        &mut self,
        loader: Arc<dyn Fn() -> Vec<ConfiguredProviderInfo> + Send + Sync>,
    ) {
        self.providers_loader = Some(loader);
    }

    /// Show the modal.
    pub fn show(&mut self) {
        self.visible = true;
        self.step = ConfigStep::Provider;
        self.form = ConfigFormData::default();
        self.provider_selected = 0;
        self.api_key_masked = true;
        self.cursor = 0;
        self.error = None;
        self.models = ModelList::Idle;
        self.models_rx = None;
        self.models_for = None;
        self.model_highlight = None;
        // Pre-select the default provider
        self.form.provider_kind = Some(ProviderKind::all()[self.provider_selected]);
        self.form.base_url = ProviderKind::all()[self.provider_selected]
            .default_base_url()
            .to_string();
    }

    /// Hide the modal.
    pub fn hide(&mut self) {
        self.visible = false;
    }

    /// Check if visible.
    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// Get current step.
    pub fn step(&self) -> ConfigStep {
        self.step
    }

    pub fn handle_key_with_clipboard(
        &mut self,
        key: crossterm::event::KeyEvent,
        clipboard: &mut crate::ui::clipboard::Clipboard,
    ) -> bool {
        if self.visible && crate::ui::clipboard::is_paste_key(key) {
            use crossterm::event::KeyEventKind;
            #[cfg(windows)]
            let fire = key.kind == KeyEventKind::Release && !crate::ui::clipboard::is_ctrl_v(key);
            #[cfg(not(windows))]
            let fire = key.kind == KeyEventKind::Press;
            if fire && let Some(text) = clipboard.get_text() {
                self.paste(&text);
            }
            return true;
        }
        self.handle_key(key)
    }

    pub fn handle_mouse_with_clipboard(
        &mut self,
        mouse: crossterm::event::MouseEvent,
        clipboard: &mut crate::ui::clipboard::Clipboard,
    ) -> bool {
        use crossterm::event::{MouseButton, MouseEventKind};
        if self.visible && mouse.kind == MouseEventKind::Down(MouseButton::Right) {
            let inner = self.inner_area.get();
            if super::rect_contains(inner, mouse.column, mouse.row)
                && let Some(text) = clipboard.get_text()
            {
                self.paste(&text);
            }
            return true;
        }
        self.handle_mouse(mouse)
    }

    /// Handle keyboard input. Returns true if the key was handled.
    pub fn handle_key(&mut self, key: crossterm::event::KeyEvent) -> bool {
        if !self.visible {
            return false;
        }

        use crossterm::event::{KeyCode, KeyModifiers};

        match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                // Ctrl+C: abort entirely
                self.abort();
                return true;
            }
            KeyCode::Esc => {
                // Esc: back/cancel (on step 1, cancel entirely)
                if self.step == ConfigStep::Provider {
                    self.abort();
                } else {
                    self.prev_step();
                }
                return true;
            }
            KeyCode::Enter => {
                // Enter: next step / confirm
                if self.step == ConfigStep::Confirm {
                    self.save_and_complete();
                } else {
                    if self.step == ConfigStep::Model {
                        self.accept_highlighted_model();
                    }
                    self.next_step();
                }
                return true;
            }
            KeyCode::Tab if self.step != ConfigStep::ConfiguredProviders => {
                if key.modifiers.contains(KeyModifiers::SHIFT) {
                    self.prev_field();
                } else {
                    self.next_field();
                }
                return true;
            }
            _ => {}
        }

        // Field-specific input handling
        match self.step {
            ConfigStep::Provider => self.handle_provider_key(key),
            ConfigStep::BaseUrl => {
                Self::handle_text_input(key, &mut self.form.base_url, &mut self.cursor)
            }
            ConfigStep::ApiKey => {
                Self::handle_text_input(key, &mut self.form.api_key, &mut self.cursor)
            }
            ConfigStep::Socks5Proxy => {
                Self::handle_text_input(key, &mut self.form.socks5_proxy, &mut self.cursor)
            }
            ConfigStep::ProviderLabel => {
                Self::handle_text_input(key, &mut self.form.provider_label, &mut self.cursor)
            }
            ConfigStep::Model => self.handle_model_key(key),
            ConfigStep::Confirm => match key.code {
                KeyCode::Left => {
                    self.cycle_reasoning(false);
                    true
                }
                KeyCode::Right => {
                    self.cycle_reasoning(true);
                    true
                }
                _ => false,
            },
            ConfigStep::ConfiguredProviders => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    self.step = ConfigStep::Provider;
                    true
                }
                KeyCode::Char('d') | KeyCode::Delete => {
                    if self.configured_providers.is_empty() {
                        return true;
                    }
                    let Some(path) = user_config_path() else {
                        self.error =
                            Some("Cannot locate your home directory for the config file.".into());
                        return true;
                    };
                    self.remove_selected_provider(&path);
                    true
                }
                KeyCode::Up | KeyCode::BackTab => {
                    self.move_provider_highlight(-1);
                    true
                }
                KeyCode::Down | KeyCode::Tab => {
                    self.move_provider_highlight(if key.modifiers.contains(KeyModifiers::SHIFT) {
                        -1
                    } else {
                        1
                    });
                    true
                }
                KeyCode::PageUp | KeyCode::PageDown => {
                    let page = self.provider_list_hit.get().2.max(1) as isize;
                    self.move_provider_highlight(if key.code == KeyCode::PageUp {
                        -page
                    } else {
                        page
                    });
                    true
                }
                KeyCode::Home => {
                    self.provider_highlight = 0;
                    true
                }
                KeyCode::End => {
                    self.provider_highlight = self.configured_providers.len().saturating_sub(1);
                    true
                }
                _ => true,
            },
        }
    }

    fn move_provider_highlight(&mut self, delta: isize) {
        self.provider_highlight = self
            .provider_highlight
            .saturating_add_signed(delta)
            .min(self.configured_providers.len().saturating_sub(1));
    }

    fn remove_selected_provider(&mut self, path: &std::path::Path) {
        let Some(provider) = self.configured_providers.get(self.provider_highlight) else {
            return;
        };
        let name = provider.name.clone();
        if self
            .result_tx
            .as_ref()
            .is_some_and(|tx| tx.is_closed() || tx.capacity() == 0)
        {
            self.error = Some("Provider removal is pending; try again on the next frame.".into());
            return;
        }
        if let Err(error) = remove_provider_from_config(path, &name) {
            self.error = Some(format!("Could not remove provider: {error}"));
            return;
        }
        if let Some(loader) = &self.providers_loader {
            self.configured_providers = loader();
        } else {
            self.configured_providers.remove(self.provider_highlight);
        }
        self.move_provider_highlight(0);
        self.error = None;
        if let Some(tx) = &self.result_tx {
            let _ = tx.try_send(ConfigModalResult::ProviderRemoved {
                path: path.to_path_buf(),
                name,
            });
        }
    }

    /// The model field doubles as the list filter: typing narrows the list, ↑/↓ move
    /// through it, and Ctrl+R reloads it.
    fn handle_model_key(&mut self, key: crossterm::event::KeyEvent) -> bool {
        use crossterm::event::{KeyCode, KeyModifiers};
        let page = self.model_list_hit.get().2.max(1) as isize;
        match key.code {
            KeyCode::Down => self.move_model_highlight(1),
            KeyCode::Up => self.move_model_highlight(-1),
            KeyCode::PageDown => self.move_model_highlight(page),
            KeyCode::PageUp => self.move_model_highlight(-page),
            KeyCode::Char('r') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.start_model_fetch(true);
            }
            _ if key.modifiers.contains(KeyModifiers::CONTROL) => return false,
            _ => {
                let handled = Self::handle_text_input(key, &mut self.form.model, &mut self.cursor);
                if handled {
                    self.model_highlight = None;
                }
                return handled;
            }
        }
        true
    }

    fn handle_provider_key(&mut self, key: crossterm::event::KeyEvent) -> bool {
        use crossterm::event::KeyCode;
        let providers = ProviderKind::all();
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.provider_selected = self.provider_selected.saturating_sub(1);
                true
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.provider_selected = (self.provider_selected + 1).min(providers.len() - 1);
                true
            }
            KeyCode::Char(c @ '1'..='9') => {
                let idx = c as usize - '1' as usize;
                if idx < providers.len() {
                    self.provider_selected = idx;
                }
                true
            }
            KeyCode::Char('v') => {
                if let Some(loader) = &self.providers_loader {
                    self.configured_providers = loader();
                    self.provider_highlight = 0;
                    self.step = ConfigStep::ConfiguredProviders;
                }
                true
            }
            _ => false,
        }
    }

    /// Paste text into the focused text field (base URL, API key or model). Surrounding
    /// whitespace and control characters, such as a trailing newline, are dropped.
    pub fn paste(&mut self, text: &str) {
        if !self.visible {
            return;
        }
        let clean: String = text.trim().chars().filter(|c| !c.is_control()).collect();
        let text = match self.step {
            ConfigStep::BaseUrl => &mut self.form.base_url,
            ConfigStep::ApiKey => &mut self.form.api_key,
            ConfigStep::Socks5Proxy => &mut self.form.socks5_proxy,
            ConfigStep::ProviderLabel => &mut self.form.provider_label,
            ConfigStep::Model => &mut self.form.model,
            ConfigStep::Provider | ConfigStep::Confirm | ConfigStep::ConfiguredProviders => return,
        };
        self.cursor = self.cursor.min(text.chars().count());
        let byte = text
            .char_indices()
            .nth(self.cursor)
            .map_or(text.len(), |(i, _)| i);
        text.insert_str(byte, &clean);
        self.cursor += clean.chars().count();
        self.model_highlight = None;
    }

    /// Handle text input for a single field (static to avoid borrow conflicts with &mut self).
    fn handle_text_input(
        key: crossterm::event::KeyEvent,
        text: &mut String,
        cursor: &mut usize,
    ) -> bool {
        use crossterm::event::{KeyCode, KeyModifiers};
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return false;
        }
        *cursor = (*cursor).min(text.chars().count());
        let byte = text
            .char_indices()
            .nth(*cursor)
            .map_or(text.len(), |(i, _)| i);
        match key.code {
            KeyCode::Backspace => {
                if *cursor > 0 {
                    let previous = text.char_indices().nth(*cursor - 1).unwrap().0;
                    text.replace_range(previous..byte, "");
                    *cursor -= 1;
                }
                true
            }
            KeyCode::Delete => {
                if byte < text.len() {
                    text.remove(byte);
                }
                true
            }
            KeyCode::Left => {
                *cursor = cursor.saturating_sub(1);
                true
            }
            KeyCode::Right => {
                *cursor = (*cursor + 1).min(text.chars().count());
                true
            }
            KeyCode::Home => {
                *cursor = 0;
                true
            }
            KeyCode::End => {
                *cursor = text.chars().count();
                true
            }
            KeyCode::Char(c) if !c.is_control() => {
                text.insert(byte, c);
                *cursor += 1;
                true
            }
            _ => false,
        }
    }

    fn next_step(&mut self) {
        if let Some(error) = self.current_step_error() {
            self.error = Some(error);
            return;
        }
        self.step = match self.step {
            ConfigStep::Provider => {
                self.form.provider_kind = Some(ProviderKind::all()[self.provider_selected]);
                // Prefill base URL based on provider
                let kind = self.form.provider_kind.unwrap();
                self.form.base_url = kind.default_base_url().to_string();
                // Pre-fill label for predefined OpenAI-compatible providers
                match kind {
                    ProviderKind::OpenRouter => {
                        self.form.provider_label = "OpenRouter".to_string();
                    }
                    ProviderKind::Ollama => {
                        self.form.provider_label = "Ollama".to_string();
                    }
                    _ => {
                        self.form.provider_label.clear();
                    }
                }
                ConfigStep::BaseUrl
            }
            ConfigStep::BaseUrl => ConfigStep::ApiKey,
            ConfigStep::ApiKey => ConfigStep::Socks5Proxy,
            ConfigStep::Socks5Proxy => {
                // Show ProviderLabel step only for Custom OpenAI-compatible providers
                let kind = self.form.provider_kind.unwrap_or(ProviderKind::OpenRouter);
                if matches!(kind, ProviderKind::OpenAICompatible) {
                    ConfigStep::ProviderLabel
                } else {
                    ConfigStep::Model
                }
            }
            ConfigStep::ProviderLabel => ConfigStep::Model,
            ConfigStep::Model => ConfigStep::Confirm,
            ConfigStep::Confirm => ConfigStep::Confirm,
            ConfigStep::ConfiguredProviders => ConfigStep::ConfiguredProviders,
        };
        self.error = None;
        self.reset_cursor();
        if self.step == ConfigStep::Model {
            self.start_model_fetch(false);
        }
        self.emit_step_event();
    }

    fn prev_step(&mut self) {
        self.step = match self.step {
            ConfigStep::Provider => ConfigStep::Provider,
            ConfigStep::BaseUrl => ConfigStep::Provider,
            ConfigStep::ApiKey => ConfigStep::BaseUrl,
            ConfigStep::Socks5Proxy => ConfigStep::ApiKey,
            ConfigStep::ProviderLabel => ConfigStep::Socks5Proxy,
            ConfigStep::Model => {
                let kind = self.form.provider_kind.unwrap_or(ProviderKind::OpenRouter);
                if matches!(kind, ProviderKind::OpenAICompatible) {
                    ConfigStep::ProviderLabel
                } else {
                    ConfigStep::Socks5Proxy
                }
            }
            ConfigStep::Confirm => ConfigStep::Model,
            ConfigStep::ConfiguredProviders => ConfigStep::Provider,
        };
        self.error = None;
        self.reset_cursor();
        self.emit_step_event();
    }

    fn reset_cursor(&mut self) {
        self.cursor = match self.step {
            ConfigStep::BaseUrl => self.form.base_url.chars().count(),
            ConfigStep::ApiKey => self.form.api_key.chars().count(),
            ConfigStep::Socks5Proxy => self.form.socks5_proxy.chars().count(),
            ConfigStep::ProviderLabel => self.form.provider_label.chars().count(),
            ConfigStep::Model => self.form.model.chars().count(),
            _ => 0,
        };
    }

    fn next_field(&mut self) {
        // Within a step, move focus; between steps, Enter advances
        // For now, Tab on a step just stays (single field per step)
    }

    fn prev_field(&mut self) {
        // Same as next_field — single field per step
    }

    fn current_step_error(&self) -> Option<String> {
        match self.step {
            ConfigStep::Provider if self.form.provider_kind.is_none() => {
                Some("Choose a provider to continue.".into())
            }
            ConfigStep::BaseUrl if self.form.base_url.trim().is_empty() => {
                Some("Base URL is required.".into())
            }
            ConfigStep::ApiKey
                if self
                    .form
                    .provider_kind
                    .unwrap_or(ProviderKind::OpenRouter)
                    .requires_api_key()
                    && self.form.api_key.trim().is_empty() =>
            {
                Some("API key is required for this provider.".into())
            }
            ConfigStep::Socks5Proxy => validate_socks5_proxy(&self.form.socks5_proxy).err(),
            ConfigStep::ProviderLabel if self.form.provider_label.trim().is_empty() => {
                Some("Provider label is required for OpenAI-compatible providers.".into())
            }
            ConfigStep::Model if self.form.model.trim().is_empty() => {
                Some("Model is required.".into())
            }
            _ => None,
        }
    }

    fn validate_current_step(&self) -> bool {
        self.current_step_error().is_none()
    }

    fn abort(&mut self) {
        let _ = self
            .result_tx
            .as_ref()
            .and_then(|tx| tx.try_send(ConfigModalResult::Cancelled).ok());
        self.visible = false;
        self.emit_close_event(false);
    }

    fn save_and_complete(&mut self) {
        if !self.validate_current_step() {
            return;
        }
        if let Err(error) = validate_socks5_proxy(&self.form.socks5_proxy) {
            self.error = Some(error);
            return;
        }
        let kind = self.form.provider_kind.unwrap_or(ProviderKind::OpenRouter);

        let Some(path) = user_config_path() else {
            self.error = Some("Cannot locate your home directory for the config file.".into());
            return;
        };
        if let Err(e) = write_config_file(&path, &self.form, self.selected_listing()) {
            // Stay on the confirm step so the user can read why and retry or abort.
            self.error = Some(e);
            return;
        }

        let result = ConfigModalResult::Saved {
            path: path.clone(),
            data: self.form.clone(),
        };
        let _ = self
            .result_tx
            .as_ref()
            .and_then(|tx| tx.try_send(result.clone()).ok());

        self.visible = false;
        self.emit_close_event(true);

        // Emit config_saved event
        let _ = crate::events::Event::config_saved(
            path.to_string_lossy().to_string(),
            kind.label().to_string(),
            self.form.model_name(),
            self.form.base_url.clone(),
        );
    }

    fn emit_step_event(&self) {
        let _ = crate::events::Event::config_modal(
            ConfigModalAction::Step,
            Some(self.step.as_u8()),
            Some(self.form_data_json()),
        );
    }

    fn emit_close_event(&self, completed: bool) {
        let _ = crate::events::Event::config_modal(
            ConfigModalAction::Close,
            None,
            Some(serde_json::json!({ "completed": completed })),
        );
    }

    fn form_data_json(&self) -> serde_json::Value {
        serde_json::json!({
            "provider_kind": self.form.provider_kind.as_ref().map(|p| p.label()),
            "base_url": self.form.base_url,
            "api_key": if self.form.api_key.is_empty() { None } else { Some("***") },
            "socks5_proxy": if self.form.socks5_proxy.is_empty() { None } else { Some(&self.form.socks5_proxy) },
            "model": self.form.model,
        })
    }

    /// Render the modal.
    fn step_title(&self) -> String {
        let has_label_step = matches!(
            self.form.provider_kind,
            Some(ProviderKind::OpenAICompatible)
        );
        if has_label_step {
            self.step.title().to_string()
        } else {
            let (n, name) = match self.step {
                ConfigStep::Provider => (1, "Provider"),
                ConfigStep::BaseUrl => (2, "Base URL"),
                ConfigStep::ApiKey => (3, "API Key"),
                ConfigStep::Socks5Proxy => (4, "SOCKS5 Proxy"),
                ConfigStep::ProviderLabel => (5, "Provider Label"),
                ConfigStep::Model => (5, "Model"),
                ConfigStep::Confirm => (6, "Confirm & Save"),
                ConfigStep::ConfiguredProviders => (0, "Configured Providers"),
            };
            format!("Step {n}/6 — {name}")
        }
    }

    pub fn render(&self, area: RRect, buf: &mut Buffer) {
        if !self.visible {
            return;
        }

        // 18 body rows plus the frame and its padding.
        let panel_area = overlay::centered(area, 70, 50, 100, 18 + overlay::chrome_height());
        let inner = overlay::modal_frame(
            buf,
            panel_area,
            &self.step_title(),
            None,
            Tone::Normal,
            &self.theme,
        );
        self.inner_area.set(inner);

        let mut lines: Vec<Line> = Vec::new();

        // Hint line
        lines.push(Line::from(Span::styled(
            "Enter: next/save · Esc: back · Ctrl+C: abort",
            self.theme.style(SemanticRole::CanvasMuted),
        )));
        lines.push(Line::from(Span::styled(
            "Ctrl+V / right click: paste",
            self.theme.style(SemanticRole::CanvasMuted),
        )));

        match self.step {
            ConfigStep::Provider => self.render_provider_step(&mut lines),
            ConfigStep::BaseUrl => self.render_base_url_step(&mut lines),
            ConfigStep::ApiKey => self.render_api_key_step(&mut lines),
            ConfigStep::Socks5Proxy => self.render_socks5_proxy_step(&mut lines),
            ConfigStep::ProviderLabel => self.render_provider_label_step(&mut lines),
            ConfigStep::Model => {
                // Room for the list: the body minus the fixed lines around it.
                let rows = inner.height.saturating_sub(9).clamp(1, 10) as usize;
                self.render_model_step(&mut lines, rows)
            }
            ConfigStep::Confirm => self.render_confirm_step(&mut lines),
            ConfigStep::ConfiguredProviders => self.render_configured_providers(&mut lines),
        }

        Paragraph::new(lines)
            .alignment(Alignment::Left)
            .render(inner, buf);
    }

    fn render_provider_step(&self, lines: &mut Vec<Line>) {
        lines.push(Line::from(vec![Span::styled(
            "Select provider kind:",
            self.theme
                .style(SemanticRole::CanvasFg)
                .add_modifier(Modifier::BOLD),
        )]));
        lines.push(Line::from(""));

        let providers = ProviderKind::all();
        let width = self.inner_area.get().width as usize;
        for (idx, provider) in providers.iter().enumerate() {
            let selected = idx == self.provider_selected;
            lines.push(overlay::selected_row(
                vec![Span::styled(
                    provider.label(),
                    self.theme.style(SemanticRole::CanvasFg),
                )],
                width,
                selected,
                &self.theme,
            ));
        }
        lines.push(Line::from(""));
        lines.push(Line::from(vec![Span::styled(
            "Enter: continue · ↑/↓ (or 1-6): select · v: configured providers",
            self.theme.style(SemanticRole::CanvasMuted),
        )]));
    }

    /// Render the list of all configured providers.
    fn render_configured_providers(&self, lines: &mut Vec<Line>) {
        self.provider_list_hit.set((0, 0, 0));
        lines.push(Line::from(vec![Span::styled(
            "Configured providers:",
            self.theme
                .style(SemanticRole::CanvasFg)
                .add_modifier(Modifier::BOLD),
        )]));
        lines.push(Line::from(""));

        if self.configured_providers.is_empty() {
            lines.push(Line::from(vec![Span::styled(
                "  (none configured)",
                self.theme.style(SemanticRole::CanvasMuted),
            )]));
        } else {
            let width = self.inner_area.get().width as usize;
            let provider = &self.configured_providers[self.provider_highlight];
            let details = wrap_line(
                Line::from(vec![
                    Span::styled(
                        "Base URL: ",
                        self.theme
                            .style(SemanticRole::CanvasFg)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        provider.base_url.clone(),
                        self.theme.style(SemanticRole::CanvasMuted),
                    ),
                ]),
                width,
                1,
                "Base URL: ".len(),
            );
            let fixed_rows = details.len() + 8 + usize::from(self.error.is_some());
            let rows = (self.inner_area.get().height as usize)
                .saturating_sub(fixed_rows)
                .max(1);
            let offset = self
                .provider_highlight
                .saturating_sub(rows.saturating_sub(1));
            let shown = rows.min(self.configured_providers.len().saturating_sub(offset));
            self.provider_list_hit
                .set((self.inner_area.get().y + 4, offset, shown));
            for (idx, provider) in self
                .configured_providers
                .iter()
                .enumerate()
                .skip(offset)
                .take(rows)
            {
                let selected = idx == self.provider_highlight;
                let name = provider
                    .label
                    .as_deref()
                    .filter(|label| !label.trim().is_empty())
                    .map(str::trim)
                    .map(str::to_string)
                    .unwrap_or_else(|| provider_kind_label(&provider.kind));
                let api_key_hint = if provider.has_api_key {
                    "key set"
                } else {
                    "no key"
                };
                let suffix = format!("  · {api_key_hint}");
                let name = ellipsize(&name, width.saturating_sub(suffix.len() + 1).max(1));
                lines.push(overlay::selected_row(
                    vec![
                        Span::styled(name, self.theme.style(SemanticRole::CanvasFg)),
                        Span::styled(suffix, self.theme.style(SemanticRole::CanvasMuted)),
                    ],
                    width,
                    selected,
                    &self.theme,
                ));
            }
            lines.push(Line::from(""));
            lines.extend(details);
        }
        lines.push(Line::from(""));
        lines.push(Line::from(vec![Span::styled(
            "Press Esc or q to return. ↑/↓ choose, d or Delete to remove.",
            self.theme.style(SemanticRole::CanvasMuted),
        )]));
        if let Some(error) = &self.error {
            lines.push(Line::from(vec![Span::styled(
                error.clone(),
                self.theme
                    .style(SemanticRole::Error)
                    .add_modifier(Modifier::BOLD),
            )]));
        }
    }

    fn render_text_field(&self, text: &str, masked: bool) -> Line<'static> {
        use unicode_width::UnicodeWidthChar;
        let chars: Vec<char> = text.chars().map(|c| if masked { '*' } else { c }).collect();
        let cursor = self.cursor.min(chars.len());
        let available = self.inner_area.get().width.saturating_sub(4) as usize;
        let mut start = cursor;
        let mut width = 0;
        while start > 0 {
            let next = chars[start - 1].width().unwrap_or(0);
            if width + next > available {
                break;
            }
            width += next;
            start -= 1;
        }
        let style = self.theme.style(SemanticRole::CanvasFg);
        Line::from(vec![
            Span::styled(
                format!("> {}", chars[start..cursor].iter().collect::<String>()),
                style,
            ),
            Span::styled(
                chars.get(cursor).copied().unwrap_or(' ').to_string(),
                style.add_modifier(Modifier::REVERSED),
            ),
            Span::styled(
                chars[cursor.saturating_add(1).min(chars.len())..]
                    .iter()
                    .collect::<String>(),
                style,
            ),
        ])
    }

    fn render_base_url_step(&self, lines: &mut Vec<Line>) {
        lines.push(Line::from(vec![Span::styled(
            "Base URL:",
            self.theme
                .style(SemanticRole::CanvasFg)
                .add_modifier(Modifier::BOLD),
        )]));
        lines.push(Line::from(""));
        lines.push(self.render_text_field(&self.form.base_url, false));
        if self.form.base_url.is_empty() {
            lines.push(Line::from(vec![Span::styled(
                "  (default: https://openrouter.ai/api/v1)",
                self.theme.style(SemanticRole::CanvasMuted),
            )]));
        }
        lines.push(Line::from(""));
        lines.push(Line::from(vec![Span::styled(
            "Type the API base URL for your provider.",
            self.theme.style(SemanticRole::CanvasMuted),
        )]));
    }

    fn render_api_key_step(&self, lines: &mut Vec<Line>) {
        let kind = self.form.provider_kind.unwrap_or(ProviderKind::OpenRouter);
        if !kind.requires_api_key() {
            lines.push(Line::from(vec![Span::styled(
                "API Key: (not required for Ollama)",
                self.theme
                    .style(SemanticRole::CanvasFg)
                    .add_modifier(Modifier::BOLD),
            )]));
            lines.push(Line::from(""));
            lines.push(Line::from(vec![Span::styled(
                "> skipped",
                self.theme.style(SemanticRole::CanvasMuted),
            )]));
        } else {
            lines.push(Line::from(vec![Span::styled(
                "API Key:",
                self.theme
                    .style(SemanticRole::CanvasFg)
                    .add_modifier(Modifier::BOLD),
            )]));
            lines.push(Line::from(""));
            lines.push(self.render_text_field(&self.form.api_key, self.api_key_masked));
            lines.push(Line::from(vec![Span::styled(
                "  (toggle masking not yet implemented; use {env:VAR} or {file:path} for secrets)",
                self.theme.style(SemanticRole::CanvasMuted),
            )]));
        }
        lines.push(Line::from(""));
        lines.push(Line::from(vec![Span::styled(
            "Enter your provider API key. For secrets, use {env:VAR} or {file:path}.",
            self.theme.style(SemanticRole::CanvasMuted),
        )]));
    }

    fn render_socks5_proxy_step(&self, lines: &mut Vec<Line>) {
        lines.push(Line::from(vec![Span::styled(
            "SOCKS5 proxy (optional):",
            self.theme
                .style(SemanticRole::CanvasFg)
                .add_modifier(Modifier::BOLD),
        )]));
        lines.push(Line::from(""));
        lines.push(self.render_text_field(&self.form.socks5_proxy, false));
        lines.push(Line::from(""));
        lines.push(Line::from(vec![Span::styled(
            "Leave blank for a direct connection. Use socks5://host:port or socks5h://host:port.",
            self.theme.style(SemanticRole::CanvasMuted),
        )]));
        if let Some(error) = self
            .current_step_error()
            .filter(|_| self.step == ConfigStep::Socks5Proxy)
        {
            lines.push(Line::from(vec![Span::styled(
                error,
                self.theme
                    .style(SemanticRole::Error)
                    .add_modifier(Modifier::BOLD),
            )]));
        }
    }

    fn render_provider_label_step(&self, lines: &mut Vec<Line>) {
        lines.push(Line::from(vec![Span::styled(
            "Provider label:",
            self.theme
                .style(SemanticRole::CanvasFg)
                .add_modifier(Modifier::BOLD),
        )]));
        lines.push(Line::from(""));
        lines.push(self.render_text_field(&self.form.provider_label, false));
        lines.push(Line::from(""));
        lines.push(Line::from(vec![Span::styled(
            "Enter a short name for this provider (shown in the model picker).",
            self.theme.style(SemanticRole::CanvasMuted),
        )]));
        if let Some(error) = self
            .current_step_error()
            .filter(|_| self.step == ConfigStep::ProviderLabel)
        {
            lines.push(Line::from(vec![Span::styled(
                error,
                self.theme
                    .style(SemanticRole::Error)
                    .add_modifier(Modifier::BOLD),
            )]));
        }
    }

    fn render_model_step(&self, lines: &mut Vec<Line>, max_rows: usize) {
        lines.push(Line::from(vec![Span::styled(
            "Model:",
            self.theme
                .style(SemanticRole::CanvasFg)
                .add_modifier(Modifier::BOLD),
        )]));
        lines.push(Line::from(""));
        lines.push(self.render_text_field(&self.form.model, false));

        let muted = self.theme.style(SemanticRole::CanvasMuted);
        let mut list_rows = Vec::new();
        let status = match &self.models {
            ModelList::Idle => None,
            ModelList::Loading => Some(("Fetching the provider's models…".to_string(), muted)),
            ModelList::Failed(e) => Some((
                format!("Couldn't list models: {e}. Type the name instead."),
                self.theme.style(SemanticRole::Warn),
            )),
            ModelList::Loaded(entries) => {
                let matches = self.filtered_models();
                let labels = super::model_picker::model_list_labels(entries);
                let text = if matches.is_empty() {
                    format!(
                        "{} models, none match. Enter uses what you typed.",
                        entries.len()
                    )
                } else {
                    format!(
                        "{} of {} models · ↑/↓ choose, Enter confirm, type to filter",
                        matches.len(),
                        entries.len()
                    )
                };
                // Keep the highlighted row on screen.
                let offset = self
                    .model_highlight
                    .map_or(0, |h| h.saturating_sub(max_rows - 1));
                let width = self.inner_area.get().width as usize;
                for (pos, &i) in matches.iter().enumerate().skip(offset).take(max_rows) {
                    list_rows.push(overlay::selected_row(
                        vec![Span::styled(
                            labels[i].clone(),
                            self.theme.style(SemanticRole::CanvasFg),
                        )],
                        width,
                        self.model_highlight == Some(pos),
                        &self.theme,
                    ));
                }
                let hidden = matches.len().saturating_sub(offset + max_rows);
                if hidden > 0 {
                    list_rows.push(Line::from(vec![Span::styled(
                        format!("  … {hidden} more, keep typing to narrow"),
                        muted,
                    )]));
                }
                Some((text, muted))
            }
        };
        match status {
            Some((text, style)) => lines.push(Line::from(vec![Span::styled(text, style)])),
            None if self.form.model.is_empty() => lines.push(Line::from(vec![Span::styled(
                "  (e.g., gpt-4o, gpt-4o-mini, claude-3-5-sonnet)",
                muted,
            )])),
            None => {}
        }

        // Remember where the list sits for mouse clicks.
        if matches!(self.models, ModelList::Loaded(_)) {
            let offset = self
                .model_highlight
                .map_or(0, |h| h.saturating_sub(max_rows - 1));
            let total = self.filtered_models().len();
            self.model_list_hit.set((
                self.inner_area.get().y + lines.len() as u16,
                offset,
                total.saturating_sub(offset).min(max_rows),
            ));
        } else {
            self.model_list_hit.set((0, 0, 0));
        }
        lines.extend(list_rows);

        lines.push(Line::from(""));
        lines.push(Line::from(vec![Span::styled(
            "Type a model name or pick one from the list. Ctrl+R reloads the list.",
            muted,
        )]));
    }

    fn render_confirm_step(&self, lines: &mut Vec<Line>) {
        let kind = self.form.provider_kind.unwrap_or(ProviderKind::OpenRouter);
        lines.push(Line::from(vec![Span::styled(
            "Confirm & Save:",
            self.theme
                .style(SemanticRole::CanvasFg)
                .add_modifier(Modifier::BOLD),
        )]));
        lines.push(Line::from(""));

        let mut fields = vec![("Provider", kind.label().to_string())];
        if !self.form.provider_label.trim().is_empty() {
            fields.push(("Label", self.form.provider_label.trim().to_string()));
        }
        fields.extend([
            ("Base URL", self.form.base_url.clone()),
            (
                "API Key",
                if self.form.api_key.is_empty() {
                    "(not set)".to_string()
                } else {
                    "***set***".to_string()
                },
            ),
            (
                "SOCKS5 proxy",
                if self.form.socks5_proxy.trim().is_empty() {
                    "(direct connection)".to_string()
                } else {
                    self.form.socks5_proxy.trim().to_string()
                },
            ),
            (
                "Model",
                self.selected_listing().map_or_else(
                    || self.form.model.clone(),
                    |entry| entry.display_name().to_string(),
                ),
            ),
        ]);

        for (label, value) in fields {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("  {:<12}", label),
                    self.theme.style(SemanticRole::CanvasMuted),
                ),
                Span::styled(value, self.theme.style(SemanticRole::CanvasFg)),
            ]));
        }
        if !self.reasoning_levels().is_empty() {
            let level = self.chosen_reasoning().unwrap_or("default (model decides)");
            lines.push(Line::from(vec![
                Span::styled(
                    format!("  {:<12}", "Thinking"),
                    self.theme.style(SemanticRole::CanvasMuted),
                ),
                Span::styled(
                    format!("◂ {level} ▸"),
                    self.theme
                        .style(SemanticRole::CanvasFg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("  ←/→ change", self.theme.style(SemanticRole::CanvasMuted)),
            ]));
        }

        lines.push(Line::from(""));
        let target = user_config_path().map_or_else(
            || "your user config".to_string(),
            |p| p.display().to_string(),
        );
        lines.push(Line::from(vec![Span::styled(
            format!("Saved to {target} (applies to every project)."),
            self.theme.style(SemanticRole::CanvasMuted),
        )]));
        if !self.model_is_capable() {
            lines.push(Line::from(vec![Span::styled(
                "Unknown model: saving cautious [model.capabilities] (edit the file to change).",
                self.theme.style(SemanticRole::Warn),
            )]));
        } else if self
            .selected_listing()
            .is_some_and(|entry| entry.context.is_some() && entry.tool_calling.is_some())
        {
            lines.push(Line::from(vec![Span::styled(
                "Capabilities source: provider model listing.",
                self.theme.style(SemanticRole::CanvasMuted),
            )]));
        } else if crate::config::is_known_model(self.form.model.trim()) {
            lines.push(Line::from(vec![Span::styled(
                if self.selected_listing().is_some() {
                    "Capabilities sources: model catalog and provider listing."
                } else {
                    "Capabilities source: model catalog."
                },
                self.theme.style(SemanticRole::CanvasMuted),
            )]));
        }
        if let Some(error) = &self.error {
            lines.push(Line::from(vec![Span::styled(
                format!("Could not save: {error}"),
                self.theme
                    .style(SemanticRole::Error)
                    .add_modifier(Modifier::BOLD),
            )]));
        }
        lines.push(Line::from(vec![Span::styled(
            "Press Enter to save and continue, or Esc to go back.",
            self.theme.style(SemanticRole::CanvasMuted),
        )]));
    }

    /// Take the pending result, if any.
    pub fn take_result(&mut self) -> Option<ConfigModalResult> {
        None
    }
}

/// Validate optional proxy input before it is persisted or used for model listing.
fn validate_socks5_proxy(value: &str) -> Result<(), String> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(());
    }
    let url = reqwest::Url::parse(value)
        .map_err(|error| format!("SOCKS5 proxy must be a valid URL: {error}"))?;
    if !matches!(url.scheme(), "socks5" | "socks5h") || url.host_str().is_none() {
        return Err("SOCKS5 proxy must use socks5:// or socks5h:// and include a host.".into());
    }
    Ok(())
}

/// The user-level config file the setup writes (`<user config dir>/config.toml`), which
/// is the global layer every project reads. Kept out of the repo so a pasted API key
/// can't be committed, and read even from untrusted projects.
fn user_config_path() -> Option<PathBuf> {
    crate::context::memory::user_config_dir().map(|d| d.join("config.toml"))
}

fn listed_has_levels(listed: Option<&crate::model::list::ListedModel>) -> bool {
    listed.is_some_and(|entry| {
        entry
            .reasoning_levels
            .as_ref()
            .is_some_and(|l| !l.is_empty())
    })
}

/// Merge the form into `root`, leaving every other setting alone.
fn apply_form(
    root: &mut toml::Table,
    form: &ConfigFormData,
    listed: Option<&crate::model::list::ListedModel>,
) {
    fn table<'a>(root: &'a mut toml::Table, key: &str) -> &'a mut toml::Table {
        let entry = root
            .entry(key)
            .or_insert_with(|| toml::Value::Table(Default::default()));
        if !entry.is_table() {
            *entry = toml::Value::Table(Default::default());
        }
        match entry {
            toml::Value::Table(t) => t,
            _ => unreachable!("replaced with a table above"),
        }
    }
    let kind = form.provider_kind.unwrap_or(ProviderKind::OpenRouter);

    let model = table(root, "model");
    let name = form.model_name();
    let same_model = model.get("name").and_then(toml::Value::as_str) == Some(name.as_str());
    model.insert("name".into(), name.into());
    // A level picked in setup is one the provider lists for this model. Otherwise drop a
    // level saved for a different model, which would no longer validate; keep a
    // hand-written one for the same model.
    let listed_level = form.reasoning.as_deref().filter(|level| {
        listed
            .and_then(|entry| entry.reasoning_levels.as_deref())
            .is_some_and(|levels| levels.iter().any(|l| l == level))
    });
    match listed_level {
        Some(level) => {
            model.insert("reasoning".into(), level.to_string().into());
        }
        None if !same_model || listed_has_levels(listed) => {
            model.remove("reasoning");
        }
        None => {}
    }
    let listing_has_required =
        listed.is_some_and(|entry| entry.context.is_some() && entry.tool_calling.is_some());
    if !crate::config::is_known_model(form.model.trim()) && !listing_has_required {
        // okeanos never guesses a self-hosted model's abilities, so a model it can't
        // look up must declare them. Start conservative; the file is meant to be edited.
        let caps = table(model, "capabilities");
        let context = listed
            .and_then(|entry| entry.context)
            .map(|value| toml::Value::Integer(value as i64))
            .unwrap_or(toml::Value::Integer(32_768));
        let tools = listed
            .and_then(|entry| entry.tool_calling)
            .map(toml::Value::Boolean)
            .unwrap_or(toml::Value::Boolean(false));
        for (key, value) in [
            ("tool_calling", tools),
            ("structured_output", toml::Value::Boolean(false)),
            (
                "thinking",
                toml::Value::Boolean(listed.and_then(|entry| entry.reasoning).unwrap_or(false)),
            ),
            ("temperature_supported", toml::Value::Boolean(true)),
            ("max_context", context),
            (
                "max_output",
                listed
                    .and_then(|entry| entry.max_output)
                    .map(|value| toml::Value::Integer(value as i64))
                    .unwrap_or(toml::Value::Integer(4_096)),
            ),
            ("tier", toml::Value::String("small".into())),
        ] {
            caps.entry(key).or_insert(value);
        }
    }

    // Local Ollama ignores the key, but a provider section only counts as configured
    // when it has one.
    let api_key = match form.api_key.trim() {
        "" if !kind.requires_api_key() => "ollama",
        key => key,
    };

    // Determine the provider name: use the user label if set, otherwise the kind.
    // Providers are always stored under [providers.<name>]; there is no special-cased
    // default provider anymore.
    let providers_table = table(root, "providers");
    let provider = table(providers_table, form.provider_name());
    provider.insert("kind".into(), kind.config_kind().to_string().into());
    provider.insert("base_url".into(), form.base_url.trim().to_string().into());
    provider.insert("api_key".into(), api_key.to_string().into());
    // Write provider label for OpenAI-compatible providers (OpenRouter, Ollama, Custom)
    if matches!(
        kind,
        ProviderKind::OpenRouter | ProviderKind::Ollama | ProviderKind::OpenAICompatible
    ) && !form.provider_label.trim().is_empty()
    {
        provider.insert(
            "label".into(),
            form.provider_label.trim().to_string().into(),
        );
    } else {
        provider.remove("label");
    }
    let proxy = form.socks5_proxy.trim();
    if proxy.is_empty() {
        provider.remove("socks5_proxy");
    } else {
        provider.insert("socks5_proxy".into(), proxy.to_string().into());
    }

    table(root, "permissions")
        .entry("allow_list")
        .or_insert_with(|| ["todo", "read", "grep"].map(String::from).to_vec().into());
}

/// Write the form into the config at `path`, creating it (and its directory) if needed.
/// An existing file is merged, not replaced, and copied to `<path>.bak` first. Invalid
/// TOML in an existing file is an error rather than something to overwrite.
fn write_config_file(
    path: &std::path::Path,
    form: &ConfigFormData,
    listed: Option<&crate::model::list::ListedModel>,
) -> Result<(), String> {
    use std::io::Write;

    let (mut root, existed) = match std::fs::read_to_string(path) {
        Ok(text) => {
            let root = text.parse::<toml::Table>().map_err(|e| {
                format!(
                    "{} is not valid TOML ({e}); fix or remove it first",
                    path.display()
                )
            })?;
            (root, true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (toml::Table::new(), false),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    apply_form(&mut root, form, listed);

    let mut out = String::new();
    if !existed {
        out.push_str(
            "# okeanos configuration, created by the in-app provider setup.\n\
             # Secrets can also be written as {env:VAR} or {file:path}.\n\n",
        );
    }
    out.push_str(&toml::to_string_pretty(&root).map_err(|e| e.to_string())?);

    let io = |what: &str, e: std::io::Error| format!("{what} {}: {e}", path.display());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| io("cannot create the directory for", e))?;
    }
    if existed {
        let backup = path.with_extension("toml.bak");
        std::fs::copy(path, &backup).map_err(|e| io("cannot back up", e))?;
    }

    // Write beside the target and rename, so a crash never leaves a half-written config.
    let tmp = path.with_extension("toml.tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(&tmp)
        .and_then(|mut f| f.write_all(out.as_bytes()))
        .map_err(|e| io("cannot write", e))?;
    std::fs::rename(&tmp, path).map_err(|e| io("cannot replace", e))
}

/// Remove the provider section named `name` from the config file at `path`.
///
/// Backs up the existing file to `<path>.bak` first and writes atomically. Returns an
/// error if the file doesn't exist, isn't valid TOML, or has no such provider section.
fn remove_provider_from_config(path: &std::path::Path, name: &str) -> Result<(), String> {
    use std::io::Write;

    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let mut root = text.parse::<toml::Table>().map_err(|e| {
        format!(
            "{} is not valid TOML ({e}); fix or remove it first",
            path.display()
        )
    })?;

    let Some(providers) = root.get_mut("providers").and_then(|v| v.as_table_mut()) else {
        return Err(format!("no [providers] section in {}", path.display()));
    };

    if providers.remove(name).is_none() {
        return Err(format!("provider '{name}' is not configured",));
    }

    // Drop an empty providers table to keep the file tidy.
    if providers.is_empty() {
        root.remove("providers");
    }

    let mut out = String::new();
    out.push_str(&toml::to_string_pretty(&root).map_err(|e| e.to_string())?);

    let io = |what: &str, e: std::io::Error| format!("{what} {}: {e}", path.display());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| io("cannot create the directory for", e))?;
    }
    let backup = path.with_extension("toml.bak");
    std::fs::copy(path, &backup).map_err(|e| io("cannot back up", e))?;

    let tmp = path.with_extension("toml.tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(&tmp)
        .and_then(|mut f| f.write_all(out.as_bytes()))
        .map_err(|e| io("cannot write", e))?;
    std::fs::rename(&tmp, path).map_err(|e| io("cannot replace", e))
}

impl Default for ConfigModal {
    fn default() -> Self {
        Self::new(crate::ui::theme::Theme::default_dark())
    }
}

fn provider_kind_label(kind: &str) -> String {
    match kind {
        "openai-compatible" => "OpenAI-compatible".into(),
        "anthropic" => "Anthropic".into(),
        "openai" => "OpenAI".into(),
        "google" => "Google Gemini".into(),
        other => format!("{other} provider"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn configured_provider(name: &str) -> ConfiguredProviderInfo {
        ConfiguredProviderInfo {
            name: name.into(),
            kind: "openai-compatible".into(),
            base_url: "https://provider.example.invalid/v1/models/a-very-long-custom-endpoint-that-is-too-wide-to-display-on-one-line/with-more-path-segments".into(),
            has_api_key: true,
            label: None,
        }
    }

    #[test]
    fn configured_provider_navigation_scrolls_and_mouse_selects_visible_rows() {
        use crate::ui::components::test_util::{buffer_text, mouse};
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
        for (width, height) in [(80, 24), (120, 40)] {
            let mut modal = ConfigModal::new(test_theme());
            modal.show();
            modal.step = ConfigStep::ConfiguredProviders;
            modal.configured_providers = (0..20)
                .map(|i| configured_provider(&format!("p{i:02}")))
                .collect();
            modal.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
            assert_eq!(modal.provider_highlight, 1);
            modal.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT));
            assert_eq!(modal.provider_highlight, 0);
            assert_eq!(modal.step, ConfigStep::ConfiguredProviders);
            modal.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
            let area = RRect::new(0, 0, width, height);
            let mut buffer = Buffer::empty(area);
            modal.render(area, &mut buffer);
            let text = buffer_text(&buffer);
            assert!(text.contains("OpenAI-compatible"));
            assert!(text.contains("Base URL:"));
            assert!(!text.contains("[providers.p19]"));
            let mut displayed_url = String::new();
            let mut collecting_url = false;
            for line in text.lines() {
                let Some((_, body)) = line.split_once('│') else {
                    continue;
                };
                let Some((body, _)) = body.rsplit_once('│') else {
                    continue;
                };
                let body = if collecting_url {
                    body
                } else if let Some((_, url)) = body.split_once("Base URL: ") {
                    collecting_url = true;
                    url
                } else {
                    continue;
                };
                if body.trim().is_empty() {
                    break;
                }
                displayed_url.extend(body.chars().filter(|ch| !ch.is_whitespace()));
            }
            assert_eq!(
                displayed_url,
                "https://provider.example.invalid/v1/models/a-very-long-custom-endpoint-that-is-too-wide-to-display-on-one-line/with-more-path-segments"
            );
            let (top, offset, shown) = modal.provider_list_hit.get();
            assert!(shown > 0);
            let x = modal.inner_area.get().x;
            modal.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), x, top));
            assert_eq!(modal.provider_highlight, offset);
            modal.handle_mouse(mouse(MouseEventKind::ScrollDown, x, top));
            assert_eq!(modal.provider_highlight, (offset + 1).min(19));
            modal.handle_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
            modal.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
            assert_eq!(modal.provider_highlight, 0);
        }
    }

    #[test]
    fn removing_selected_provider_preserves_others_and_notifies_session_owner() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[providers.first]\napi_key = \"test\"\n[providers.second]\napi_key = \"test\"\n",
        )
        .unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let mut modal = ConfigModal::new(test_theme());
        modal.set_result_tx(tx);
        modal.configured_providers =
            vec![configured_provider("first"), configured_provider("second")];
        modal.provider_highlight = 1;
        modal.remove_selected_provider(&path);
        let root: toml::Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
        assert!(root["providers"].get("first").is_some());
        assert!(root["providers"].get("second").is_none());
        assert_eq!(modal.provider_highlight, 0);
        assert!(
            matches!(rx.try_recv(), Ok(ConfigModalResult::ProviderRemoved {name, ..}) if name == "second")
        );
    }

    fn test_theme() -> Arc<Theme> {
        Theme::default_dark()
    }

    #[test]
    fn test_config_modal_new() {
        let modal = ConfigModal::new(test_theme());
        assert!(!modal.is_visible());
        assert_eq!(modal.step(), ConfigStep::Provider);
    }

    #[test]
    fn test_provider_kind_default_base_url() {
        assert_eq!(
            ProviderKind::OpenRouter.default_base_url(),
            "https://openrouter.ai/api/v1"
        );
        assert_eq!(
            ProviderKind::Ollama.default_base_url(),
            "http://localhost:11434/v1"
        );
        assert!(!ProviderKind::Ollama.requires_api_key());
        assert!(ProviderKind::OpenRouter.requires_api_key());
    }

    #[test]
    fn test_show_hide() {
        let mut modal = ConfigModal::new(test_theme());
        modal.show();
        assert!(modal.is_visible());
        modal.hide();
        assert!(!modal.is_visible());
    }

    #[test]
    fn test_next_step_provider_to_base_url() {
        let mut modal = ConfigModal::new(test_theme());
        modal.show();
        // Provider is pre-selected at index 0
        assert!(modal.validate_current_step());
        modal.next_step();
        assert_eq!(modal.step(), ConfigStep::BaseUrl);
    }

    fn loaded_modal(ids: &[&str]) -> ConfigModal {
        let mut modal = ConfigModal::new(test_theme());
        modal.show();
        modal.step = ConfigStep::Model;
        modal.models = ModelList::Loaded(
            ids.iter()
                .map(|s| crate::model::list::ListedModel {
                    id: s.to_string(),
                    ..Default::default()
                })
                .collect(),
        );
        modal
    }

    fn press(modal: &mut ConfigModal, code: crossterm::event::KeyCode) {
        modal.handle_key(crossterm::event::KeyEvent::new(
            code,
            crossterm::event::KeyModifiers::NONE,
        ));
    }

    #[test]
    fn test_typing_filters_models_and_arrows_pick_one() {
        use crossterm::event::KeyCode;
        let mut modal = loaded_modal(&["gpt-4o", "gpt-4o-mini", "claude-3", "gpt-3.5"]);
        for c in "gpt mini".chars() {
            press(&mut modal, KeyCode::Char(c));
        }
        assert_eq!(modal.filtered_models(), [1]);

        // Enter with nothing highlighted keeps exactly what was typed.
        let mut typed = loaded_modal(&["gpt-4o"]);
        typed.form.model = "my-custom-model".into();
        press(&mut typed, KeyCode::Enter);
        assert_eq!(typed.step, ConfigStep::Confirm);
        assert_eq!(typed.form.model, "my-custom-model");

        // Down highlights the first match, Enter takes it.
        press(&mut modal, KeyCode::Down);
        assert_eq!(modal.model_highlight, Some(0));
        press(&mut modal, KeyCode::Enter);
        assert_eq!(modal.form.model, "gpt-4o-mini");
        assert_eq!(modal.step, ConfigStep::Confirm);
    }

    #[test]
    fn test_highlight_clamps_returns_to_typing_and_resets_on_edit() {
        use crossterm::event::KeyCode;
        let mut modal = loaded_modal(&["a", "b", "c"]);
        for _ in 0..10 {
            press(&mut modal, KeyCode::Down);
        }
        assert_eq!(modal.model_highlight, Some(2));
        press(&mut modal, KeyCode::Up);
        press(&mut modal, KeyCode::Up);
        press(&mut modal, KeyCode::Up);
        assert_eq!(
            modal.model_highlight, None,
            "up from the first row returns to typing"
        );

        press(&mut modal, KeyCode::Down);
        press(&mut modal, KeyCode::Char('x'));
        assert_eq!(modal.model_highlight, None, "editing resets the highlight");
    }

    #[test]
    fn test_clicking_a_listed_model_selects_it() {
        use crate::ui::components::test_util::click;
        let mut modal = loaded_modal(&["alpha", "beta", "gamma"]);
        let area = RRect::new(0, 0, 100, 30);
        modal.render(area, &mut Buffer::empty(area));

        let (top, _, shown) = modal.model_list_hit.get();
        assert_eq!(shown, 3);
        let inner = modal.inner_area.get();
        modal.handle_mouse(click(inner.x + 3, top + 1));
        assert_eq!(modal.form.model, "beta");
        assert_eq!(modal.step, ConfigStep::Confirm);
    }

    #[test]
    fn test_long_model_list_scrolls_with_the_highlight() {
        use crossterm::event::KeyCode;
        let ids: Vec<String> = (0..50).map(|i| format!("model-{i:02}")).collect();
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let mut modal = loaded_modal(&refs);
        let area = RRect::new(0, 0, 100, 30);
        for _ in 0..30 {
            press(&mut modal, KeyCode::Down);
        }
        let mut buf = Buffer::empty(area);
        modal.render(area, &mut buf);
        let text: String = (0..area.height)
            .flat_map(|y| (0..area.width).map(move |x| (x, y)))
            .map(|(x, y)| buf[(x, y)].symbol().to_string())
            .collect();
        assert!(
            text.contains("▸ model-29"),
            "highlighted row must be visible"
        );
        assert!(!text.contains("model-00"));
    }

    #[test]
    fn test_error_state_still_allows_typing_a_model() {
        use crossterm::event::KeyCode;
        let mut modal = ConfigModal::new(test_theme());
        modal.show();
        modal.step = ConfigStep::Model;
        modal.models = ModelList::Failed("the request timed out".into());
        for c in "m1".chars() {
            press(&mut modal, KeyCode::Char(c));
        }
        press(&mut modal, KeyCode::Down); // nothing to highlight
        assert_eq!(modal.model_highlight, None);
        press(&mut modal, KeyCode::Enter);
        assert_eq!(modal.form.model, "m1");
        assert_eq!(modal.step, ConfigStep::Confirm);
    }

    #[tokio::test]
    async fn test_entering_the_model_step_fetches_the_list() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf).await;
            let body = r#"{"data":[{"id":"zeta"},{"id":"alpha"}]}"#;
            let _ = s
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await;
        });

        let mut modal = ConfigModal::new(test_theme());
        modal.show();
        modal.form.provider_kind = Some(ProviderKind::OpenAICompatible);
        modal.form.base_url = base;
        modal.form.api_key = "k".into();
        modal.step = ConfigStep::ApiKey;
        modal.next_step();
        assert_eq!(modal.step, ConfigStep::Socks5Proxy);
        modal.next_step();
        // For OpenAICompatible, there's a ProviderLabel step before Model
        assert_eq!(modal.step, ConfigStep::ProviderLabel);
        modal.form.provider_label = "MyProvider".into();
        modal.next_step();
        assert_eq!(modal.step, ConfigStep::Model);
        assert!(matches!(modal.models, ModelList::Loading));

        for _ in 0..200 {
            modal.poll_models();
            if !matches!(modal.models, ModelList::Loading) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        match &modal.models {
            ModelList::Loaded(entries) => {
                assert_eq!(
                    entries
                        .iter()
                        .map(|entry| entry.id.as_str())
                        .collect::<Vec<_>>(),
                    ["alpha", "zeta"]
                )
            }
            other => panic!("expected a loaded list, got {other:?}"),
        }
    }

    #[test]
    fn test_ollama_still_asks_for_a_model() {
        let mut modal = ConfigModal::new(test_theme());
        modal.show();
        modal.provider_selected = 2; // Ollama
        modal.next_step(); // Provider -> BaseUrl
        modal.next_step(); // BaseUrl -> ApiKey (optional for Ollama)
        assert_eq!(modal.step(), ConfigStep::ApiKey);
        modal.next_step(); // ApiKey -> optional proxy
        assert_eq!(modal.step(), ConfigStep::Socks5Proxy);
        modal.next_step(); // Proxy -> Model
        assert_eq!(modal.step(), ConfigStep::Model);
        // A model name is required before moving on.
        modal.next_step();
        assert_eq!(modal.step(), ConfigStep::Model);
    }

    #[test]
    fn test_optional_socks5_proxy_validates_and_persists() {
        let mut modal = ConfigModal::new(test_theme());
        modal.show();
        modal.form.provider_kind = Some(ProviderKind::Anthropic);
        modal.step = ConfigStep::Socks5Proxy;
        modal.form.socks5_proxy = "https://proxy.example:1080".into();
        modal.next_step();
        assert_eq!(modal.step(), ConfigStep::Socks5Proxy);
        assert_eq!(
            modal.error.as_deref(),
            Some("SOCKS5 proxy must use socks5:// or socks5h:// and include a host.")
        );

        modal.form.socks5_proxy = "socks5h://proxy.example:1080".into();
        modal.next_step();
        assert_eq!(modal.step(), ConfigStep::Model);

        let mut root = toml::Table::new();
        apply_form(&mut root, &modal.form, None);
        assert_eq!(
            root["providers"]["anthropic"]["socks5_proxy"].as_str(),
            Some("socks5h://proxy.example:1080")
        );

        modal.form.socks5_proxy.clear();
        apply_form(&mut root, &modal.form, None);
        assert!(
            root["providers"]["anthropic"]
                .as_table()
                .unwrap()
                .get("socks5_proxy")
                .is_none()
        );
    }

    #[test]
    fn test_apply_form_preserves_previous_provider() {
        let mut root = toml::Table::new();
        let mut first = form(ProviderKind::OpenRouter, "sk-or-123");
        first.base_url = "https://openrouter.ai/api/v1".into();
        apply_form(&mut root, &first, None);

        assert_eq!(
            root["providers"]["openai-compatible"]["kind"].as_str(),
            Some("openai-compatible")
        );

        let mut second = form(ProviderKind::Google, "AIza-xyz");
        second.base_url = "https://generativelanguage.googleapis.com".into();
        apply_form(&mut root, &second, None);

        // New provider is now stored under [providers.google]
        assert_eq!(root["providers"]["google"]["kind"].as_str(), Some("google"));
        assert_eq!(
            root["providers"]["google"]["base_url"].as_str(),
            Some("https://generativelanguage.googleapis.com")
        );

        // Previous provider is preserved under [providers.openai-compatible]
        assert_eq!(
            root["providers"]["openai-compatible"]["base_url"].as_str(),
            Some("https://openrouter.ai/api/v1")
        );
        assert_eq!(
            root["providers"]["openai-compatible"]["api_key"].as_str(),
            Some("sk-or-123")
        );
    }

    fn form(kind: ProviderKind, key: &str) -> ConfigFormData {
        ConfigFormData {
            provider_kind: Some(kind),
            base_url: "https://example.com/v1".into(),
            api_key: key.into(),
            socks5_proxy: String::new(),
            provider_label: String::new(),
            model: "my-model".into(),
            reasoning: None,
        }
    }

    #[test]
    fn test_setup_saves_a_provider_listed_thinking_level() {
        let listed = crate::model::list::ListedModel {
            id: "my-model".into(),
            context: Some(64_000),
            tool_calling: Some(true),
            reasoning: Some(true),
            reasoning_levels: Some(vec!["low".into(), "high".into()]),
            ..Default::default()
        };
        let mut modal = ConfigModal::new(test_theme());
        modal.show();
        modal.form = form(ProviderKind::OpenAICompatible, "k");
        modal.models = ModelList::Loaded(vec![listed.clone()]);
        modal.step = ConfigStep::Confirm;
        let right = crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Right,
            crossterm::event::KeyModifiers::NONE,
        );
        let left = crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Left,
            crossterm::event::KeyModifiers::NONE,
        );
        assert_eq!(modal.chosen_reasoning(), None);
        modal.handle_key(right);
        assert_eq!(modal.chosen_reasoning(), Some("low"));
        modal.handle_key(right);
        modal.handle_key(right);
        assert_eq!(modal.chosen_reasoning(), None, "wraps back to default");
        modal.handle_key(left);
        assert_eq!(modal.chosen_reasoning(), Some("high"));

        let mut root = toml::Table::new();
        apply_form(&mut root, &modal.form, Some(&listed));
        assert_eq!(root["model"]["reasoning"].as_str(), Some("high"));

        // Back to default removes the saved level.
        modal.handle_key(right);
        apply_form(&mut root, &modal.form, Some(&listed));
        assert!(root["model"].as_table().unwrap().get("reasoning").is_none());

        // A level saved for another model is dropped when the model changes.
        root["model"]
            .as_table_mut()
            .unwrap()
            .insert("reasoning".into(), "max".into());
        let mut other = form(ProviderKind::OpenAICompatible, "k");
        other.model = "other-model".into();
        apply_form(&mut root, &other, None);
        assert!(root["model"].as_table().unwrap().get("reasoning").is_none());

        // A hand-written level for the same unlisted model is kept.
        root["model"]
            .as_table_mut()
            .unwrap()
            .insert("reasoning".into(), "deep".into());
        apply_form(&mut root, &other, None);
        assert_eq!(root["model"]["reasoning"].as_str(), Some("deep"));
    }

    fn temp_config() -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("okeanos-cfg-{}", uuid::Uuid::new_v4()));
        (dir.join("nested").join("config.toml"), dir)
    }

    #[cfg(feature = "config-file")]
    #[test]
    fn test_write_config_creates_file_that_loads_as_config() {
        let (path, dir) = temp_config();
        // Quotes and backslashes in the key must survive.
        write_config_file(
            &path,
            &form(ProviderKind::OpenAICompatible, r#"sk-"a\b"#),
            None,
        )
        .unwrap();

        let config = crate::config::Config::load_from_raw(Some(&path), None).unwrap();
        // The saved file must pass validation, or the app can't start with it.
        config.validate().unwrap();
        let provider = config.providers.get("openai-compatible").unwrap();
        assert_eq!(provider.kind.as_deref(), Some("openai-compatible"));
        assert_eq!(provider.base_url.as_deref(), Some("https://example.com/v1"));
        assert_eq!(provider.api_key.as_deref(), Some(r#"sk-"a\b"#));
        assert_eq!(
            config.model.unwrap().name.as_deref(),
            Some("openai-compatible/my-model")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(feature = "config-file")]
    #[test]
    fn setup_routes_provider_local_ids_and_preserves_credentials() {
        for label in ["OpenRouter", " My gateway ", ""] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.toml");
            let secret_path = dir.path().join("key.txt");
            std::fs::write(&secret_path, "test-openrouter-key").unwrap();
            let mut data = form(
                ProviderKind::OpenRouter,
                &format!("{{file:{}}}", secret_path.display()),
            );
            data.base_url = "https://openrouter.ai/api/v1".into();
            data.provider_label = label.into();
            data.model = " vendor/fixture-chat:free ".into();
            write_config_file(&path, &data, None).unwrap();

            let config = crate::config::Config::load_from_raw(Some(&path), None).unwrap();
            config.validate().unwrap();
            let name = config.model.as_ref().unwrap().name.as_deref().unwrap();
            assert_eq!(name, data.model_name());
            let (spec, id) = crate::model::registry::resolve(&config, name);
            let spec = spec.expect("setup selection must resolve before the first prompt");
            assert_eq!(id, "vendor/fixture-chat:free");
            assert_eq!(spec.base_url, data.base_url);
            assert_eq!(spec.api_key, "test-openrouter-key");
            assert!(
                crate::model::registry::build_from_config(
                    &config,
                    name,
                    &config.to_model_capabilities(None),
                )
                .is_some()
            );
            let raw = std::fs::read_to_string(&path).unwrap();
            assert!(!raw.contains("test-openrouter-key"));
        }
    }

    #[test]
    fn test_write_config_merges_and_backs_up_existing_file() {
        let (path, dir) = temp_config();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let original = "[ui]\ntheme = \"light\"\n\n[model]\nname = \"old\"\ntier = \"small\"\n";
        std::fs::write(&path, original).unwrap();

        write_config_file(&path, &form(ProviderKind::Anthropic, "sk-ant"), None).unwrap();

        let merged: toml::Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
        assert_eq!(merged["ui"]["theme"].as_str(), Some("light"));
        assert_eq!(merged["model"]["name"].as_str(), Some("anthropic/my-model"));
        assert_eq!(merged["model"]["tier"].as_str(), Some("small"));
        assert_eq!(
            merged["providers"]["anthropic"]["kind"].as_str(),
            Some("anthropic")
        );
        assert_eq!(
            std::fs::read_to_string(path.with_extension("toml.bak")).unwrap(),
            original
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn test_write_config_refuses_to_overwrite_invalid_toml() {
        let (path, dir) = temp_config();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "this is = = not toml").unwrap();

        let err = write_config_file(&path, &form(ProviderKind::OpenRouter, "k"), None).unwrap_err();
        assert!(err.contains("not valid TOML"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "this is = = not toml"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn test_known_model_gets_no_capabilities_or_tier_pin() {
        let mut root = toml::Table::new();
        let mut known = form(ProviderKind::OpenAI, "k");
        known.model = "gpt-4o".into();
        apply_form(&mut root, &known, None);
        assert!(
            root["model"]
                .as_table()
                .unwrap()
                .get("capabilities")
                .is_none()
        );
        assert!(root["model"].as_table().unwrap().get("tier").is_none());
    }

    #[test]
    fn test_unknown_model_declares_cautious_capabilities() {
        let mut root = toml::Table::new();
        apply_form(&mut root, &form(ProviderKind::OpenAICompatible, "k"), None);
        let caps = root["model"]["capabilities"].as_table().unwrap();
        assert_eq!(caps["tool_calling"].as_bool(), Some(false));
        assert_eq!(caps["tier"].as_str(), Some("small"));
    }

    #[test]
    fn test_listing_capabilities_prevent_setup_fallbacks() {
        let mut root = toml::Table::new();
        let listed = crate::model::list::ListedModel {
            id: "my-model".into(),
            context: Some(64_000),
            tool_calling: Some(true),
            ..Default::default()
        };
        apply_form(
            &mut root,
            &form(ProviderKind::OpenAICompatible, "k"),
            Some(&listed),
        );
        assert!(
            root["model"]
                .as_table()
                .unwrap()
                .get("capabilities")
                .is_none()
        );
    }

    #[test]
    fn test_partial_listing_uses_cautious_values_only_for_missing_fields() {
        let mut root = toml::Table::new();
        let listed = crate::model::list::ListedModel {
            id: "my-model".into(),
            context: Some(64_000),
            max_output: Some(8_000),
            ..Default::default()
        };
        apply_form(
            &mut root,
            &form(ProviderKind::OpenAICompatible, "k"),
            Some(&listed),
        );
        let caps = root["model"]["capabilities"].as_table().unwrap();
        assert_eq!(caps["max_context"].as_integer(), Some(64_000));
        assert_eq!(caps["max_output"].as_integer(), Some(8_000));
        assert_eq!(caps["tool_calling"].as_bool(), Some(false));
    }

    #[test]
    fn test_ollama_without_key_still_counts_as_configured() {
        let mut root = toml::Table::new();
        apply_form(&mut root, &form(ProviderKind::Ollama, ""), None);
        assert_eq!(
            root["providers"]["openai-compatible"]["api_key"].as_str(),
            Some("ollama")
        );
    }

    #[test]
    fn test_paste_goes_to_current_text_field_cleaned() {
        let mut modal = ConfigModal::new(test_theme());
        modal.show();
        modal.paste("ignored on the provider step");
        assert!(modal.form.api_key.is_empty());

        modal.next_step(); // BaseUrl
        modal.form.base_url.clear();
        modal.paste("  https://example.com/v1\r\n");
        assert_eq!(modal.form.base_url, "https://example.com/v1");

        modal.next_step(); // ApiKey
        modal.paste("sk-abc\n");
        assert_eq!(modal.form.api_key, "sk-abc");
    }

    #[test]
    fn clipboard_shortcuts_and_right_click_paste_the_entire_key_without_advancing() {
        use crate::ui::clipboard::Clipboard;
        use crate::ui::components::test_util::mouse;
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
        let mut modal = ConfigModal::new(test_theme());
        modal.show();
        let mut clipboard = Clipboard::in_memory();
        clipboard.set_text(" https://example.com/v1\r\n").unwrap();
        modal.next_step();
        modal.form.base_url.clear();
        modal.handle_key_with_clipboard(
            KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL),
            &mut clipboard,
        );
        #[cfg(windows)]
        modal.paste(" https://example.com/v1\r\n");
        assert_eq!(modal.form.base_url, "https://example.com/v1");
        assert_eq!(modal.step(), ConfigStep::BaseUrl);
        modal.next_step();
        let key = format!("sk-test-{}", "x".repeat(120));
        clipboard.set_text(&format!("{key}\r\n")).unwrap();
        for code in [KeyCode::Char('v'), KeyCode::Insert] {
            modal.form.api_key.clear();
            modal.handle_key_with_clipboard(
                KeyEvent::new(
                    code,
                    if code == KeyCode::Insert {
                        KeyModifiers::SHIFT
                    } else {
                        KeyModifiers::CONTROL
                    },
                ),
                &mut clipboard,
            );
            #[cfg(windows)]
            if code == KeyCode::Char('v') {
                modal.paste(&key);
            }
            modal.handle_key_with_clipboard(
                KeyEvent::new_with_kind(
                    code,
                    if code == KeyCode::Insert {
                        KeyModifiers::SHIFT
                    } else {
                        KeyModifiers::CONTROL
                    },
                    crossterm::event::KeyEventKind::Release,
                ),
                &mut clipboard,
            );
            assert_eq!(modal.form.api_key, key);
            assert_eq!(modal.step(), ConfigStep::ApiKey);
        }
        let area = RRect::new(0, 0, 80, 24);
        modal.render(area, &mut Buffer::empty(area));
        let inner = modal.inner_area.get();
        modal.form.api_key.clear();
        modal.handle_mouse_with_clipboard(
            mouse(
                MouseEventKind::Down(MouseButton::Right),
                inner.x + 3,
                inner.y + 4,
            ),
            &mut clipboard,
        );
        assert_eq!(modal.form.api_key, key);
        assert_eq!(modal.step(), ConfigStep::ApiKey);
        modal.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        assert_eq!(
            modal.form.api_key, key,
            "control shortcuts must not insert letters"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_ctrl_v_does_not_duplicate_terminal_pasted_credentials() {
        use crate::ui::clipboard::Clipboard;
        use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

        for bracketed in [false, true] {
            for code in [KeyCode::Char('v'), KeyCode::Char('\u{16}')] {
                let mut modal = ConfigModal::new(test_theme());
                modal.show();
                modal.step = ConfigStep::ApiKey;
                let mut clipboard = Clipboard::in_memory();
                let key = "sk-test-once";
                clipboard.set_text(key).unwrap();
                for count in 1..=2 {
                    modal.handle_key_with_clipboard(
                        KeyEvent::new(code, KeyModifiers::CONTROL),
                        &mut clipboard,
                    );
                    if bracketed {
                        modal.paste(key);
                    } else {
                        for character in key.chars() {
                            modal.handle_key_with_clipboard(
                                KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE),
                                &mut clipboard,
                            );
                        }
                    }
                    modal.handle_key_with_clipboard(
                        KeyEvent::new_with_kind(code, KeyModifiers::CONTROL, KeyEventKind::Release),
                        &mut clipboard,
                    );
                    assert_eq!(modal.form.api_key, key.repeat(count));
                    assert_eq!(modal.step(), ConfigStep::ApiKey);
                }
            }
        }
    }

    #[test]
    fn setup_cursor_stays_visible_for_empty_and_long_masked_fields_at_both_sizes() {
        for (width, height) in [(80, 24), (120, 40)] {
            let mut modal = ConfigModal::new(test_theme());
            modal.show();
            modal.next_step();
            for step in [
                ConfigStep::BaseUrl,
                ConfigStep::ApiKey,
                ConfigStep::Socks5Proxy,
                ConfigStep::Model,
            ] {
                modal.step = step;
                if step == ConfigStep::ApiKey {
                    modal.form.api_key = "sk-test-do-not-display".repeat(10);
                }
                modal.reset_cursor();
                let area = RRect::new(0, 0, width, height);
                let mut buf = Buffer::empty(area);
                modal.render(area, &mut buf);
                let inner = modal.inner_area.get();
                let row = inner.y + 4;
                let cursor_cells: Vec<_> = (inner.x..inner.right())
                    .filter(|&x| buf[(x, row)].modifier.contains(Modifier::REVERSED))
                    .collect();
                assert_eq!(cursor_cells.len(), 1, "{step:?} at {width}x{height}");
                assert_eq!(buf[(cursor_cells[0], row)].symbol(), " ");
                let text: String = (inner.x..inner.right())
                    .map(|x| buf[(x, row)].symbol())
                    .collect();
                if step == ConfigStep::ApiKey {
                    assert!(text.contains("*****"));
                    assert!(!text.contains("sk-test"));
                }
            }
        }
    }

    #[test]
    fn setup_fields_edit_and_paste_at_the_unicode_cursor() {
        use crossterm::event::KeyCode;
        let mut modal = ConfigModal::new(test_theme());
        modal.show();
        modal.step = ConfigStep::ApiKey;
        modal.paste("aéz");
        press(&mut modal, KeyCode::Left);
        press(&mut modal, KeyCode::Backspace);
        modal.paste("XY");
        assert_eq!(modal.form.api_key, "aXYz");
        press(&mut modal, KeyCode::Home);
        press(&mut modal, KeyCode::Delete);
        press(&mut modal, KeyCode::Right);
        press(&mut modal, KeyCode::Char('!'));
        assert_eq!(modal.form.api_key, "X!Yz");
        press(&mut modal, KeyCode::End);
        press(&mut modal, KeyCode::Char('?'));
        assert_eq!(modal.form.api_key, "X!Yz?");
    }

    #[test]
    fn setup_filters_display_names_and_selects_original_ids() {
        use crossterm::event::KeyCode;
        let mut modal = loaded_modal(&["vendor/opaque-id:free"]);
        if let ModelList::Loaded(entries) = &mut modal.models {
            entries[0].name = Some("Friendly Model (free)".into());
        }
        modal.paste("friendly free");
        assert_eq!(modal.filtered_models(), [0]);
        press(&mut modal, KeyCode::Down);
        press(&mut modal, KeyCode::Enter);
        assert_eq!(modal.form.model, "vendor/opaque-id:free");
        let area = RRect::new(0, 0, 80, 24);
        let mut buf = Buffer::empty(area);
        modal.render(area, &mut buf);
        let text: String = buf.content().iter().map(|cell| cell.symbol()).collect();
        assert!(text.contains("Friendly Model (free)"));
    }

    #[test]
    fn setup_duplicate_model_names_keep_alias_ids_visible_after_filtering() {
        use crossterm::event::KeyCode;
        for (width, height) in [(80, 24), (120, 40)] {
            let mut modal = loaded_modal(&["alias-a", "alias-b", "alias-c", "alias-d", "unique"]);
            if let ModelList::Loaded(entries) = &mut modal.models {
                for entry in entries {
                    entry.name = Some(if entry.id == "unique" {
                        "Unique Chat".into()
                    } else {
                        "Shared Chat (provisioned)".into()
                    });
                }
            }
            let area = RRect::new(0, 0, width, height);
            let mut buf = Buffer::empty(area);
            modal.render(area, &mut buf);
            let text: String = buf.content().iter().map(|cell| cell.symbol()).collect();
            for id in ["alias-a", "alias-b", "alias-c", "alias-d"] {
                assert!(text.contains(&format!("Shared Chat (provisioned) ({id})")));
            }
            assert!(text.contains("Unique Chat"));
            assert!(!text.contains("Unique Chat (unique)"));

            modal.paste("alias-c");
            assert_eq!(modal.filtered_models(), [2]);
            let mut buf = Buffer::empty(area);
            modal.render(area, &mut buf);
            let text: String = buf.content().iter().map(|cell| cell.symbol()).collect();
            assert!(text.contains("Shared Chat (provisioned) (alias-c)"));
            press(&mut modal, KeyCode::Down);
            press(&mut modal, KeyCode::Enter);
            assert_eq!(modal.form.model, "alias-c");
        }
    }

    #[test]
    fn test_prev_step() {
        let mut modal = ConfigModal::new(test_theme());
        modal.show();
        modal.next_step();
        assert_eq!(modal.step(), ConfigStep::BaseUrl);
        modal.prev_step();
        assert_eq!(modal.step(), ConfigStep::Provider);
    }

    fn mouse(
        kind: crossterm::event::MouseEventKind,
        column: u16,
        row: u16,
    ) -> crossterm::event::MouseEvent {
        crossterm::event::MouseEvent {
            kind,
            column,
            row,
            modifiers: crossterm::event::KeyModifiers::NONE,
        }
    }

    #[test]
    fn test_mouse_click_selects_provider_and_continues() {
        use crossterm::event::{MouseButton, MouseEventKind};
        let mut modal = ConfigModal::new(test_theme());
        modal.show();
        let area = RRect::new(0, 0, 100, 30);
        modal.render(area, &mut Buffer::empty(area));

        let inner = modal.inner_area.get();
        let row = inner.y + ConfigModal::PROVIDER_ROWS_OFFSET + 2;
        modal.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            inner.x + 3,
            row,
        ));

        assert_eq!(modal.provider_selected, 2);
        assert_eq!(modal.step(), ConfigStep::BaseUrl);
        assert_eq!(modal.form.provider_kind, Some(ProviderKind::Ollama));
    }

    #[test]
    fn test_mouse_wheel_moves_provider_selection_within_bounds() {
        use crossterm::event::MouseEventKind;
        let mut modal = ConfigModal::new(test_theme());
        modal.show();
        modal.handle_mouse(mouse(MouseEventKind::ScrollUp, 0, 0));
        assert_eq!(modal.provider_selected, 0);
        modal.handle_mouse(mouse(MouseEventKind::ScrollDown, 0, 0));
        assert_eq!(modal.provider_selected, 1);
        for _ in 0..10 {
            modal.handle_mouse(mouse(MouseEventKind::ScrollDown, 0, 0));
        }
        assert_eq!(modal.provider_selected, ProviderKind::all().len() - 1);
    }

    #[cfg(feature = "config-file")]
    #[test]
    fn test_remove_provider_from_config() {
        let (path, dir) = temp_config();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let original = r#"[providers.openai-compatible]
kind = "openai-compatible"
base_url = "https://example.com/v1"
api_key = "sk-test"

[providers.anthropic]
kind = "anthropic"
base_url = "https://api.anthropic.com"
api_key = "sk-ant-123"
"#;
        std::fs::write(&path, original).unwrap();

        remove_provider_from_config(&path, "anthropic").unwrap();

        let merged: toml::Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
        assert!(merged["providers"].get("anthropic").is_none());
        assert!(merged["providers"].get("openai-compatible").is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(feature = "config-file")]
    #[test]
    fn test_remove_provider_from_config_errors_when_missing() {
        let (path, dir) = temp_config();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "[providers.foo]\nkind = \"openai-compatible\"\n").unwrap();

        let err = remove_provider_from_config(&path, "bar").unwrap_err();
        assert!(err.contains("not configured"), "{err}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(feature = "config-file")]
    #[test]
    fn test_remove_provider_from_config_errors_when_no_providers_section() {
        let (path, dir) = temp_config();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "[model]\nname = \"gpt-4o\"\n").unwrap();

        let err = remove_provider_from_config(&path, "foo").unwrap_err();
        assert!(err.contains("no [providers] section"), "{err}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(feature = "config-file")]
    #[test]
    fn test_remove_provider_from_config_removes_empty_providers_table() {
        let (path, dir) = temp_config();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "[providers.foo]\nkind = \"openai-compatible\"\n").unwrap();

        remove_provider_from_config(&path, "foo").unwrap();

        let merged: toml::Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
        assert!(merged.get("providers").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(feature = "config-file")]
    #[test]
    fn test_remove_provider_from_config_creates_backup() {
        let (path, dir) = temp_config();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let original = "[providers.foo]\nkind = \"openai-compatible\"\n";
        std::fs::write(&path, original).unwrap();

        remove_provider_from_config(&path, "foo").unwrap();

        let backup = std::fs::read_to_string(path.with_extension("toml.bak")).unwrap();
        assert_eq!(backup, original);
        let _ = std::fs::remove_dir_all(dir);
    }
}
