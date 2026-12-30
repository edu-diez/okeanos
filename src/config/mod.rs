//! Configuration layering and secret substitution.
//!
//! Loads the XDG global config (`~/.config/okeanos/config.toml`) and overlays
//! an optional project-local config (`okeanos.toml`) discovered by walking up
//! from the CWD to the git root. Project-local values override global ones.
//! Secret references (`{env:VAR}`, `{file:path}`) are substituted at load time;
//! a missing or unreadable secret fails the load closed.
//!
//! This module is feature-gated behind `config-file` (enabled by default).
//! When the feature is disabled, only programmatic config construction is available.

use std::io::Write;

mod agent_profile;
mod secret;
pub mod trust;

#[cfg(feature = "config-file")]
pub mod file_load {
    use super::*;
    use std::fs;

    /// Deep-merge two TOML values. Tables are merged recursively; for any other
    /// type, `overlay` wins.
    fn deep_merge(base: toml::Value, overlay: toml::Value) -> toml::Value {
        match (base, overlay) {
            (toml::Value::Table(mut base_map), toml::Value::Table(overlay_map)) => {
                for (k, v) in overlay_map {
                    if let Some(existing) = base_map.get_mut(&k) {
                        let existing_clone = existing.clone();
                        *existing = deep_merge(existing_clone, v);
                    } else {
                        base_map.insert(k, v);
                    }
                }
                toml::Value::Table(base_map)
            }
            (_, overlay) => overlay,
        }
    }

    fn read_file(path: &Path) -> Result<String, ConfigError> {
        fs::read_to_string(path).map_err(|e| ConfigError::IoRead {
            path: path.display().to_string(),
            source: e,
        })
    }

    fn parse_toml(path: &Path, text: &str) -> Result<toml::Value, ConfigError> {
        toml::from_str(text).map_err(|e| ConfigError::InvalidToml {
            path: path.display().to_string(),
            source: e,
        })
    }

    /// Walk `value` and substitute secret references in every string, tracking the
    /// dotted key path for error messages.
    fn substitute_secrets(value: &mut toml::Value, key_path: &str) -> Result<(), ConfigError> {
        match value {
            toml::Value::String(s) => {
                *s = secret::substitute(s, key_path)?;
            }
            toml::Value::Array(items) => {
                for (idx, item) in items.iter_mut().enumerate() {
                    let kp = if key_path.is_empty() {
                        format!("[{idx}]")
                    } else {
                        format!("{key_path}[{idx}]")
                    };
                    substitute_secrets(item, &kp)?;
                }
            }
            toml::Value::Table(map) => {
                for (k, val) in map.iter_mut() {
                    let kp = if key_path.is_empty() {
                        k.to_string()
                    } else {
                        format!("{key_path}.{k}")
                    };
                    substitute_secrets(val, &kp)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn load_from_raw(
        global: Option<&Path>,
        project: Option<&Path>,
    ) -> Result<Config, ConfigError> {
        load_merged(global, project, false).map(|(c, _)| c)
    }

    /// Load with the project overlay reduced to safe, restrictive settings.
    pub(crate) fn load_untrusted(
        global: Option<&Path>,
        project: Option<&Path>,
    ) -> Result<Config, ConfigError> {
        let (mut config, dropped) = load_merged(global, project, true)?;
        config.dropped_project_keys = dropped;
        Ok(config)
    }

    fn load_merged(
        global: Option<&Path>,
        project: Option<&Path>,
        sanitize: bool,
    ) -> Result<(Config, Vec<String>), ConfigError> {
        let mut merged = toml::Value::Table(Default::default());
        let mut dropped = Vec::new();

        if let Some(path) = global {
            let text = read_file(path)?;
            let value = parse_toml(path, &text)?;
            merged = deep_merge(merged, value);
        }

        if let Some(path) = project {
            let text = read_file(path)?;
            let mut value = parse_toml(path, &text)?;
            if sanitize {
                let (safe, d) = super::trust::sanitize_untrusted(value);
                value = safe;
                dropped = d;
            }
            merged = deep_merge(merged, value);
        }

        if merged.get("provider").is_some() {
            return Err(ConfigError::Validation {
                message: "legacy [provider] configuration is no longer supported; rename it to [providers.default] and prefix model.name with 'default/' (for example, 'default/vendor/model')".into(),
            });
        }
        substitute_secrets(&mut merged, "")?;

        let toml_string = toml::to_string(&merged).map_err(|e| ConfigError::Validation {
            message: format!("failed to serialize merged configuration: {e}"),
        })?;
        let config: Config = toml::from_str(&toml_string).map_err(|e| ConfigError::Validation {
            message: format!("failed to deserialize configuration: {e}"),
        })?;

        Ok((config, dropped))
    }
    pub fn discover_global_config() -> Option<PathBuf> {
        let path = crate::context::memory::user_config_dir()?.join("config.toml");
        if path.is_file() { Some(path) } else { None }
    }

    /// Discover the project-local config by walking up from `start_dir` (or CWD) to the git root.
    ///
    /// Returns the first `okeanos.toml` found (closest to `start_dir`). Walking stops at
    /// the directory containing a `.git` entry (the git root) or at the filesystem
    /// root.
    pub fn discover_project_config(start_dir: Option<&Path>) -> Option<PathBuf> {
        let mut dir = start_dir
            .map(|p| p.to_path_buf())
            .or_else(|| std::env::current_dir().ok())?;
        loop {
            let candidate = dir.join("okeanos.toml");
            if candidate.is_file() {
                return Some(candidate);
            }
            if dir.join(".git").exists() {
                break;
            }
            if !dir.pop() {
                break;
            }
        }
        None
    }

    /// Discover the project-local agents directory (`.okeanos/agents`).
    pub fn discover_project_agents_dir(start_dir: Option<&Path>) -> Option<PathBuf> {
        let mut dir = start_dir
            .map(|p| p.to_path_buf())
            .or_else(|| std::env::current_dir().ok())?;
        loop {
            let candidate = dir.join(".okeanos").join("agents");
            if candidate.is_dir() {
                return Some(candidate);
            }
            if dir.join(".git").exists() {
                break;
            }
            if !dir.pop() {
                break;
            }
        }
        None
    }

    /// Discover the user/global agents directory (`~/.config/okeanos/agents`).
    pub fn discover_user_agents_dir() -> Option<PathBuf> {
        let path = crate::context::memory::user_config_dir()?.join("agents");
        if path.is_dir() { Some(path) } else { None }
    }
}

// Re-export discovery functions for use in main.rs when config-file feature is enabled
#[cfg(feature = "config-file")]
pub use file_load::{
    discover_global_config, discover_project_agents_dir, discover_project_config,
    discover_user_agents_dir,
};

pub use agent_profile::{AgentProfile, AgentRegistry, WorkspaceMode};

use crate::model::{ModelCapabilities, ModelTier};
use crate::tool::builtin::EditFormat;
use serde::{Deserialize, Serialize};
#[cfg(feature = "config-file")]
use std::path::Path;
use std::path::PathBuf;
#[cfg(feature = "config-file")]
use std::sync::Arc;
use thiserror::Error;

/// Resolve `{env:VAR}` / `{file:path}` references in a secret typed into the setup, the
/// same way loading the saved config will. Returns the value unchanged without the
/// `config-file` feature.
pub fn resolve_secret(value: &str) -> Result<String, String> {
    #[cfg(feature = "config-file")]
    {
        secret::substitute(value, "provider.api_key").map_err(|e| e.to_string())
    }
    #[cfg(not(feature = "config-file"))]
    {
        Ok(value.to_string())
    }
}

/// Whether `name` is a model whose capabilities okeanos already knows: a few built-in
/// names or anything in the model catalog (bundled snapshot plus the refreshed cache).
/// Other models must have context size and tool support from a listing or config.
pub fn is_known_model(name: &str) -> bool {
    matches!(
        name,
        "gpt-4o"
            | "gpt-4o-mini"
            | "gpt-4-turbo"
            | "gpt-3.5-turbo"
            | "claude-3-5-sonnet"
            | "claude-3-haiku"
            | "gemini-1.5-pro"
            | "gemini-1.5-flash"
            | "gemini-1.0-pro"
            | "gemini-1.0-ultra"
    ) || crate::model::catalog::lookup(name).is_some()
}

/// Top-level configuration, populated from layered TOML files or programmatically.
///
/// All fields are optional so that partial configs are valid; missing fields
/// are filled in by subsystem defaults later in the pipeline.
#[derive(Clone, Default, Deserialize, Serialize)]
pub struct Config {
    #[serde(default)]
    pub model: Option<ModelSection>,
    /// Named providers, addressable as `model.name = "<name>/<model>"`.
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub providers: std::collections::HashMap<String, ProviderSection>,
    #[serde(default)]
    pub context: Option<ContextSection>,
    #[serde(default)]
    pub fallback: Option<FallbackSection>,
    #[serde(default)]
    pub permissions: Option<PermissionsSection>,
    #[serde(default)]
    pub cost: Option<CostSection>,
    #[serde(default)]
    pub ui: Option<UiSection>,
    #[serde(default)]
    pub snapshots: Option<SnapshotsSection>,
    #[serde(default)]
    pub compaction: Option<CompactionSection>,
    /// Post-edit verification command (user-trusted; ignored in untrusted project config).
    #[serde(default)]
    pub verify: Option<VerifySection>,
    /// Trusted-project checks run when the agent stops after changing files.
    #[serde(default)]
    pub checks: Vec<CheckSection>,
    /// Per-model overrides keyed by model id or glob (user-level config only).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub models: std::collections::BTreeMap<String, ModelOverride>,
    #[serde(default)]
    pub mcp: Option<McpSection>,
    #[serde(default)]
    pub rotation: Option<RotationSection>,
    #[serde(default)]
    pub tool_cache: Option<ToolCacheSection>,
    #[serde(default)]
    pub agents: Option<AgentsSection>,
    #[serde(default)]
    pub memory: Option<MemorySection>,
    /// Git remote tracking ([[git]]).
    #[serde(default)]
    pub git: Option<GitSection>,
    /// Lifecycle hooks ([[hooks]]).
    #[serde(default)]
    pub hooks: Vec<crate::harness::hooks::HookConfig>,
    /// Trust state of the project-level config (not read from files).
    #[serde(skip)]
    pub project_trust: trust::ProjectTrust,
    /// Settings dropped from an untrusted project config.
    #[serde(skip)]
    pub dropped_project_keys: Vec<String>,
}

// Custom Debug impl that redacts sensitive fields (api_key)
impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("model", &self.model)
            .field(
                "providers",
                &self
                    .providers
                    .iter()
                    .map(|(k, v)| (k, RedactedProviderSection(v)))
                    .collect::<std::collections::BTreeMap<_, _>>(),
            )
            .field("context", &self.context)
            .field("permissions", &self.permissions)
            .field("cost", &self.cost)
            .field("ui", &self.ui)
            .field("snapshots", &self.snapshots)
            .field("compaction", &self.compaction)
            .field("verify", &self.verify)
            .field("checks", &self.checks)
            .field("models", &self.models)
            .field("mcp", &self.mcp)
            .field("rotation", &self.rotation)
            .field("tool_cache", &self.tool_cache)
            .field("memory", &self.memory)
            .field("hooks", &self.hooks)
            .finish()
    }
}

struct RedactedProviderSection<'a>(&'a ProviderSection);

impl std::fmt::Debug for RedactedProviderSection<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderSection")
            .field("kind", &self.0.kind)
            .field("base_url", &self.0.base_url)
            .field("wire_api", &self.0.wire_api)
            .field(
                "api_key",
                &self.0.api_key.as_ref().map(|_| "***REDACTED***"),
            )
            .finish()
    }
}

fn validate_reasoning_levels(levels: &[String], key: &str) -> Result<(), ConfigError> {
    let mut seen = std::collections::HashSet::new();
    for level in levels {
        if level.is_empty() || level.trim() != level || level == "default" {
            return Err(ConfigError::Validation {
                message: format!(
                    "{key} entries must be non-empty reasoning levels; 'default' is reserved"
                ),
            });
        }
        if !seen.insert(level) {
            return Err(ConfigError::Validation {
                message: format!("{key} contains duplicate level '{level}'"),
            });
        }
    }
    Ok(())
}

fn validate_reasoning_template(value: &toml::Value, key: &str) -> Result<(), ConfigError> {
    match value {
        toml::Value::String(text) => {
            let mut rest = text.as_str();
            while let Some(open) = rest.find('{') {
                rest = &rest[open + 1..];
                let Some(close) = rest.find('}') else {
                    return Err(ConfigError::Validation {
                        message: format!("{key} contains an unmatched '{{'"),
                    });
                };
                let placeholder = &rest[..close];
                if placeholder != "level" {
                    return Err(ConfigError::Validation {
                        message: format!(
                            "{key} has unknown placeholder '{{{placeholder}}}'; only '{{level}}' is supported"
                        ),
                    });
                }
                rest = &rest[close + 1..];
            }
        }
        toml::Value::Array(items) => {
            for item in items {
                validate_reasoning_template(item, key)?;
            }
        }
        toml::Value::Table(items) => {
            for item in items.values() {
                validate_reasoning_template(item, key)?;
            }
        }
        _ => {}
    }
    Ok(())
}

#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ModelSection {
    pub name: Option<String>,
    pub tier: Option<String>,
    pub max_context: Option<usize>,
    pub max_output: Option<usize>,
    pub temperature: Option<f64>,
    /// Reasoning level listed by this model. "default" delegates to the provider.
    #[serde(default)]
    pub reasoning: Option<String>,
    /// Refresh the models.dev catalog cache in the background (default true).
    /// `OKEANOS_OFFLINE=1` also disables it.
    #[serde(default)]
    pub catalog_refresh: Option<bool>,
    pub edit_format: Option<String>,
    pub skills_dir: Option<PathBuf>,
    /// Explicit model capability overrides. Required context and tool support can
    /// also come from the provider listing or `[models."<id>"]`.
    #[serde(default)]
    pub capabilities: Option<ModelCapabilitiesSection>,
}

/// Explicit model capability declaration. Context size and tool support are required
/// across all sources; other fields default conservatively when unknown.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ModelCapabilitiesSection {
    /// Model supports native JSON function calling.
    pub tool_calling: Option<bool>,
    /// Model supports structured output (e.g., JSON schema constrained generation).
    pub structured_output: Option<bool>,
    /// Model supports a separate thinking/reasoning channel.
    pub thinking: Option<bool>,
    /// Maximum context window in tokens.
    pub max_context: Option<usize>,
    /// Maximum output tokens per completion.
    pub max_output: Option<usize>,
    /// Model supports temperature parameter.
    pub temperature_supported: Option<bool>,
    /// Model accepts image inputs (default false when not declared or in the catalog).
    pub vision: Option<bool>,
    /// Model tier for tiered prompts and tool selection.
    pub tier: Option<String>,
    /// Preferred edit format: "diff", "whole_file", or "str_replace".
    pub edit_format: Option<String>,
}

#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ProviderSection {
    pub kind: Option<String>,
    pub base_url: Option<String>,
    /// Optional SOCKS5 proxy for this provider's API requests.
    pub socks5_proxy: Option<String>,
    /// OpenAI only: "chat" (default) or "responses".
    #[serde(default)]
    pub wire_api: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Reasoning levels supported by every model served by this provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_levels: Option<Vec<String>>,
    /// OpenAI-compatible request-body template; `{level}` is substituted at runtime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_body: Option<toml::Value>,
    /// Provider-specific field paths in its model-list response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listing_fields: Option<std::collections::BTreeMap<String, String>>,
    /// Optional user-assigned label for display (used for openai-compatible providers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ContextSection {
    pub cap: Option<usize>,
    pub max_iterations: Option<usize>,
    pub max_elapsed_sec: Option<u64>,
}

/// Harness behavior switches. Defaults preserve the normal recovery behavior;
/// these controls are useful for controlled benchmark ablations.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct FallbackSection {
    pub enabled: Option<bool>,
    pub normalize_tool_calls: Option<bool>,
}

#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct PermissionsSection {
    pub allow_list: Option<Vec<String>>,
    /// Extra directories (besides the project root) that `write`/`edit`/`delete` may modify.
    pub extra_write_roots: Option<Vec<String>>,
    /// OS sandbox for `run`: "none" (default), "read-only" or "workspace-write" (M30).
    pub sandbox: Option<String>,
    /// Allow network access inside the sandbox (default: false).
    pub sandbox_network: Option<bool>,
    /// Rules that are always refused, e.g. `run:git push*`, `write:src/secret/**`.
    pub deny: Option<Vec<String>>,
    /// Rules that always prompt, even in `yolo` mode or with a grant.
    pub ask: Option<Vec<String>>,
    /// Rules that are auto-approved (same syntax as `deny`).
    pub allow: Option<Vec<String>>,
    /// Permission mode: "default", "accept-edits", "plan" or "yolo".
    pub mode: Option<String>,
    /// Block reading credential files such as `.env`, `~/.ssh/*` (default: true).
    pub protect_secrets: Option<bool>,
    /// When set, `run`/background-job children only inherit a small baseline plus
    /// these variable names (`*`/`?` globs allowed) instead of everything minus secrets.
    pub env_allowlist: Option<Vec<String>>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct CostSection {
    pub session_cap_usd: Option<f64>,
    pub per_turn_warning_usd: Option<f64>,
    /// Confirmation threshold for expensive tool calls in USD. None = disabled.
    /// When a tool call's estimated cost exceeds this threshold, user confirmation is required.
    pub expensive_call_confirmation_usd: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct UiSection {
    pub theme: Option<String>, // "dark" or "light"
    /// Markdown rendering mode for assistant messages: "plain", "markdown", or "auto" (default: "auto")
    pub markdown_render: Option<String>,
    /// Thinking blocks above assistant text: "collapsed" (default), "expanded" or "hidden".
    pub show_thinking: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct SnapshotsSection {
    /// Enable git snapshots (default: auto-detect .git directory)
    pub enabled: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct VerifySection {
    /// Shell command run in the project root after each successful write/edit
    /// (e.g. "cargo check --quiet"). Its pass/fail tail is shown to the model.
    pub command: Option<String>,
    /// Timeout in seconds (default: 60)
    pub timeout_secs: Option<u64>,
    /// Model tiers it applies to: "small", "mid", "frontier" (default: ["small"])
    pub tiers: Option<Vec<String>>,
    /// What to do when verification keeps failing: "report" (default) or "retry"
    /// (restore the files changed this turn and ask for a different approach).
    pub on_fail: Option<String>,
    /// Consecutive failures before a retry rollback (default: 2).
    pub retry_after: Option<u32>,
    /// Rollbacks allowed per user turn (default: 2).
    pub max_rollbacks: Option<u32>,
    /// Alternative edits tried after a failed verification (1 = off, max 5).
    pub candidates: Option<u32>,
}

/// One optional stop-time check command.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct CheckSection {
    /// Stable, human-readable name shown in failure feedback.
    pub name: String,
    /// Shell command; runs through the `run` tool's process boundary.
    pub command: String,
    /// Relative file globs that trigger this check; empty means any changed file.
    #[serde(default)]
    pub files: Vec<String>,
    /// Timeout in seconds (default: 120; max: 3600).
    pub timeout_secs: Option<u64>,
}

/// Per-model overrides (`[models."<id>"]`). Keys are an exact model id or a
/// `*`/`?` glob. Unknown keys are rejected.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ModelOverride {
    pub tier: Option<String>,
    pub edit_format: Option<String>,
    pub temperature: Option<f64>,
    pub tool_output_cap: Option<usize>,
    pub max_context: Option<usize>,
    pub max_output: Option<usize>,
    pub tool_calling: Option<bool>,
    pub vision: Option<bool>,
    pub thinking: Option<bool>,
    /// Estimated USD per million uncached input tokens.
    pub input_per_million: Option<f64>,
    /// Estimated USD per million output tokens.
    pub output_per_million: Option<f64>,
    /// Estimated USD per million cached input tokens read from the cache.
    pub cache_read_per_million: Option<f64>,
    /// Estimated USD per million input tokens written to the cache.
    pub cache_write_per_million: Option<f64>,
    /// `false` forces text-tool mode even if the model supports native calls.
    pub native_tools: Option<bool>,
    pub max_parallel_tools: Option<usize>,
    pub verify_tiers: Option<Vec<String>>,
    /// Reasoning levels accepted by this model, overriding provider/bundled defaults.
    pub reasoning_levels: Option<Vec<String>>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct CompactionSection {
    /// Enable context compaction (default: true)
    pub enabled: Option<bool>,
    /// Trigger ratio: compact when context reaches this fraction of the cap (default: 0.75)
    pub trigger_ratio: Option<f32>,
    /// Target ratio: compact down to this fraction of the cap (default: 0.5)
    pub target_ratio: Option<f32>,
    /// Number of recent tokens to preserve verbatim (default: 15000)
    pub preserve_recent_tokens: Option<usize>,
    /// Compaction strategy: "basic" (deterministic), "agentic" (LLM summary), "auto" (tier-aware)
    pub strategy: Option<String>,
    /// Optional cheaper model for agentic summarization (e.g., "openrouter/google/gemini-flash-1.5")
    pub summarizer_model: Option<String>,
    /// Per-provider native compaction settings
    #[serde(default)]
    pub providers: CompactionProvidersSection,
    /// Per-model strategy overrides (keyed by model id, or by tier name)
    #[serde(default)]
    pub model_overrides: std::collections::HashMap<String, CompactionModelOverride>,
    /// Tokens kept free for the next response; compaction triggers at `max - reserve`
    /// unless `trigger_ratio` is set (default: 16384, capped at a quarter of the window)
    pub reserve_tokens: Option<usize>,
    /// Clear old tool outputs before summarizing (default: true)
    pub prune_tool_results: Option<bool>,
    /// Most-recent tool output tokens that pruning never touches (default: 40000)
    pub prune_protect_tokens: Option<usize>,
    /// Pruning only happens when it frees at least this many tokens (default: 10000)
    pub prune_min_savings_tokens: Option<usize>,
    /// Pre-compute summaries in the background before the limit is hit (default: true)
    pub background: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct CompactionProvidersSection {
    /// OpenAI Responses API native compaction settings
    #[serde(default)]
    pub openai_responses: OpenAIResponsesCompactionSection,
    /// Anthropic native compaction settings
    #[serde(default)]
    pub anthropic: AnthropicCompactionSection,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct OpenAIResponsesCompactionSection {
    /// Use native compaction endpoint (default: true)
    pub native_enabled: Option<bool>,
    /// Native compaction version: "v1" or "v2" (default: "v2")
    pub native_version: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct AnthropicCompactionSection {
    /// Use native compaction API (default: true)
    pub native_enabled: Option<bool>,
    /// Compaction type: "on_demand" or "threshold" (default: "on_demand")
    pub compaction_type: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct CompactionModelOverride {
    /// Force strategy for this model: "basic", "agentic", or "auto"
    pub strategy: Option<String>,
    /// Override preserve_recent_tokens for this model
    pub preserve_recent_tokens: Option<usize>,
}

/// Session log rotation and compression configuration.
/// Git remote tracking configuration.
///
/// When the project root is a git repository, okeanos can fetch from its
/// remotes in the background so branch and remote state stays current while
/// the session runs. Fetches are best-effort: failures are logged and never
/// surface to the user, and no network happens at all when `auto_fetch` is
/// disabled or the host is offline.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct GitSection {
    /// Automatically `git fetch` from configured remotes in the background
    /// while okeanos runs inside a git repository (default: false).
    pub auto_fetch: Option<bool>,
    /// How long a remote-tracking ref is considered fresh before it is
    /// fetched again, in seconds (default: 300 = 5 minutes).
    pub refresh_secs: Option<u64>,
    /// Maximum time a single `git fetch` is allowed to run (default: 30).
    pub timeout_secs: Option<u64>,
    /// Whether the one-time startup prompt has been shown (not persisted).
    #[serde(skip)]
    pub prompted: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct RotationSection {
    /// Enable session log rotation (default: true)
    pub enabled: Option<bool>,
    /// Rotate at compaction boundaries (default: true)
    pub rotate_on_compaction: Option<bool>,
    /// Maximum file size in MB before forced rotation (default: 50)
    pub max_file_size_mb: Option<u64>,
    /// Compress rotated segments on the next background pass (default: true)
    pub compress_after_rotation: Option<bool>,
    /// Compression algorithm: "gzip" (default). "zstd" is deprecated and
    /// writes gzip.
    pub compression: Option<String>,
    /// Deprecated and ignored (zstd compression was removed).
    pub zstd_level: Option<i32>,
    /// Deprecated and ignored (zstd compression was removed).
    pub zstd_long_distance_matching: Option<bool>,
    /// Maximum age in days before segments are eligible for cleanup (default: 30)
    pub max_age_days: Option<u64>,
    /// Maximum number of rotated segments to keep per session (0 = unlimited, default: 20)
    pub keep_rotated_segments: Option<usize>,
    /// Background worker interval in seconds (default: 1800 = 30 min)
    pub background_worker_interval_sec: Option<u64>,
}

impl RotationSection {
    /// Warnings for deprecated settings that are accepted but no longer take effect.
    pub fn deprecation_warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        if self.compression.as_deref() == Some("zstd") {
            warnings.push(
                "rotation.compression = \"zstd\" is deprecated; rotated segments are written as gzip. Set rotation.compression = \"gzip\" to silence this warning.".to_string(),
            );
        }
        if self.zstd_level.is_some() {
            warnings.push("rotation.zstd_level is deprecated and ignored.".to_string());
        }
        if self.zstd_long_distance_matching.is_some() {
            warnings.push(
                "rotation.zstd_long_distance_matching is deprecated and ignored.".to_string(),
            );
        }
        warnings
    }
}

/// Tool result caching configuration.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ToolCacheSection {
    /// Enable tool result caching (default: false).
    pub enabled: Option<bool>,
    /// Default TTL in seconds for cacheable tools (default: 300 = 5 minutes).
    pub default_ttl_secs: Option<u64>,
    /// Per-tool TTL overrides in seconds.
    /// e.g., { read = 600, grep = 300 }
    #[serde(default)]
    pub per_tool_ttl: std::collections::HashMap<String, u64>,
    /// Maximum number of cache entries (default: 1000).
    pub max_entries: Option<usize>,
}

/// Durable memory and instruction-file configuration (M28).
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct MemorySection {
    /// Load the memory index and register `remember` (default: true).
    pub enabled: Option<bool>,
    /// Load `AGENTS.md` / `CLAUDE.md` instruction files (default: true).
    pub instructions: Option<bool>,
    /// Total byte cap across instruction files (default: 16384).
    pub max_instruction_bytes: Option<usize>,
    /// Line cap per `MEMORY.md` index (default: 200).
    pub max_index_lines: Option<usize>,
}

/// Agent profiles configuration.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct AgentsSection {
    /// Project-local agents directory (relative to config file or CWD).
    /// Default: ".okeanos/agents"
    pub project_dir: Option<String>,
    /// User/global agents directory.
    /// Default: "~/.config/okeanos/agents"
    pub user_dir: Option<String>,
}

/// MCP (Model Context Protocol) client configuration.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct McpSection {
    /// Startup policy for MCP connections.
    #[serde(default)]
    pub startup_policy: Option<String>,
    /// Withhold MCP tool schemas (use `tool_search`) above this many tools; 0 disables (default 12).
    #[serde(default)]
    pub defer_tools_over: Option<usize>,
    /// Connect the built-in no-login docs/code-search servers (context7,
    /// gh_grep) when true (default). Query text is sent to those services.
    #[serde(default)]
    pub builtin_servers: Option<bool>,
    /// List of MCP servers to connect to.
    #[serde(default)]
    pub servers: Vec<McpServerConfigSection>,
}

/// Configuration for a single MCP server.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct McpServerConfigSection {
    /// Unique name for this server (used in tool name prefixing).
    pub name: String,
    /// Command to execute for a stdio MCP server.
    #[serde(default)]
    pub command: String,
    /// Endpoint of a Streamable HTTP MCP server (instead of `command`).
    #[serde(default)]
    pub url: Option<String>,
    /// Bearer token for a Streamable HTTP MCP server (supports `{env:VAR}`).
    #[serde(default)]
    pub bearer_token: Option<String>,
    /// Treat all tools of this server as read-only (no approval prompts).
    #[serde(default)]
    pub read_only: bool,
    /// Arguments to pass to the command.
    #[serde(default)]
    pub args: Vec<String>,
    /// Environment variables to set for the server process.
    #[serde(default)]
    pub env: std::collections::HashMap<String, String>,
    /// Working directory for the server process.
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    /// Whether to enable this server (default: true).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Timeout for tool calls (seconds, default: 30).
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
}

fn default_true() -> bool {
    true
}

fn default_timeout() -> u64 {
    30
}

/// Errors raised while loading or validating configuration.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[cfg(feature = "config-file")]
    #[error("invalid TOML in {path}: {source}")]
    InvalidToml {
        path: String,
        source: toml::de::Error,
    },
    #[cfg(feature = "config-file")]
    #[error("cannot read config file {path}: {source}")]
    IoRead {
        path: String,
        source: std::io::Error,
    },
    #[error("missing required secret '{secret}' referenced by config key '{key}'")]
    MissingSecret { key: String, secret: String },
    #[error(
        "unsupported secret reference '{{{ref_}}}' for config key '{key}' (use {{env:VAR}} or {{file:path}})"
    )]
    UnsupportedSecretRef { key: String, ref_: String },
    #[error("cannot read secret file {path}: {source}")]
    SecretFileRead {
        path: String,
        source: std::io::Error,
    },
    #[error("secret file {path} is empty")]
    SecretFileEmpty { path: String },
    #[error("invalid configuration: {message}")]
    Validation { message: String },
}

impl Config {
    /// Resolve configured ReAct fallback behavior with production defaults.
    pub fn react_fallback_config(&self) -> crate::harness::react::FallbackConfig {
        let mut fallback = crate::harness::react::FallbackConfig::default();
        if let Some(section) = &self.fallback {
            fallback.enabled = section.enabled.unwrap_or(true);
            fallback.normalize_tool_calls = section.normalize_tool_calls.unwrap_or(true);
        }
        fallback
    }

    /// Load the global (XDG) config, overlay the project-local config, substitute
    /// secrets, and validate.
    ///
    /// This is a convenience method that calls `load_raw()` then `validate()`.
    #[cfg(feature = "config-file")]
    pub fn load(root: Option<&Path>) -> Result<Self, ConfigError> {
        let config = Self::load_raw(root)?;
        config.validate()?;
        Ok(config)
    }

    /// Load configuration from files without validation.
    ///
    /// Use `validate()` separately to enable CI gating without loading files.
    #[cfg(feature = "config-file")]
    pub fn load_raw(root: Option<&Path>) -> Result<Self, ConfigError> {
        let global = discover_global_config();
        let project = discover_project_config(root);
        let dir = trust::project_dir(root);
        let state = trust::status(&dir);
        if state.is_untrusted() {
            let mut config = file_load::load_untrusted(global.as_deref(), project.as_deref())?;
            config.project_trust = state;
            return Ok(config);
        }
        let mut config = Self::load_from_raw(global.as_deref(), project.as_deref())?;
        config.project_trust = state;
        Ok(config)
    }

    /// Load from explicit paths without validation (primarily for tests).
    #[cfg(feature = "config-file")]
    pub fn load_from_raw(
        global: Option<&Path>,
        project: Option<&Path>,
    ) -> Result<Self, ConfigError> {
        file_load::load_from_raw(global, project)
    }

    /// Persist a per-model tier override (`[models."<model_name>"].tier`) to the user-level
    /// global config file without touching secrets, project config, or unrelated tables.
    /// Passing `None` removes the override so automatic tier detection applies.
    #[cfg(feature = "config-file")]
    pub fn save_model_tier(model_name: &str, tier: Option<ModelTier>) -> Result<(), String> {
        let path = crate::context::memory::user_config_dir()
            .map(|d| d.join("config.toml"))
            .ok_or("Cannot locate your home directory for the config file.")?;
        Self::save_model_tier_at(&path, model_name, tier)
    }

    /// Raw TOML table edit of `path` to set or clear `[models."<model_name>"].tier`.
    /// Existing files are backed up to `<path>.bak` and updated atomically.
    #[cfg(feature = "config-file")]
    pub fn save_model_tier_at(
        path: &Path,
        model_name: &str,
        tier: Option<ModelTier>,
    ) -> Result<(), String> {
        let (mut root, existed) = match std::fs::read_to_string(path) {
            Ok(text) => {
                let table = text.parse::<toml::Table>().map_err(|e| {
                    format!(
                        "{} is not valid TOML ({e}); fix or remove it first",
                        path.display()
                    )
                })?;
                (table, true)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (toml::Table::new(), false),
            Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
        };

        match tier {
            Some(t) => {
                let models_val = root
                    .entry("models".to_string())
                    .or_insert_with(|| toml::Value::Table(toml::Table::new()));
                if !models_val.is_table() {
                    *models_val = toml::Value::Table(toml::Table::new());
                }
                let models_table = models_val.as_table_mut().expect("ensured table");
                let entry_val = models_table
                    .entry(model_name.to_string())
                    .or_insert_with(|| toml::Value::Table(toml::Table::new()));
                if !entry_val.is_table() {
                    *entry_val = toml::Value::Table(toml::Table::new());
                }
                entry_val
                    .as_table_mut()
                    .expect("ensured table")
                    .insert("tier".to_string(), toml::Value::String(t.to_string()));
            }
            None => {
                if let Some(models_table) = root.get_mut("models").and_then(|v| v.as_table_mut()) {
                    if let Some(entry_table) = models_table
                        .get_mut(model_name)
                        .and_then(|v| v.as_table_mut())
                    {
                        entry_table.remove("tier");
                        if entry_table.is_empty() {
                            models_table.remove(model_name);
                        }
                    }
                    if models_table.is_empty() {
                        root.remove("models");
                    }
                }
                // If `[model].tier` applies to this model, clear it too so `auto` takes effect.
                if let Some(model_table) = root.get_mut("model").and_then(|v| v.as_table_mut()) {
                    let applies = model_table
                        .get("name")
                        .and_then(|v| v.as_str())
                        .is_none_or(|n| n == model_name);
                    if applies {
                        model_table.remove("tier");
                    }
                }
            }
        }

        let mut out = String::new();
        if !existed {
            out.push_str(
                "# okeanos configuration\n\
                 # Secrets can also be written as {env:VAR} or {file:path}.\n\n",
            );
        }
        out.push_str(&toml::to_string_pretty(&root).map_err(|e| e.to_string())?);

        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("cannot create directory: {e}"))?;
        }
        if existed {
            let backup = path.with_extension("toml.bak");
            std::fs::copy(path, &backup).map_err(|e| format!("cannot back up: {e}"))?;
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
            .map_err(|e| format!("cannot write: {e}"))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("cannot replace: {e}"))
    }

    /// Persist `[model] name` to the user-level global config file so the last used model
    /// is restored on next startup.
    #[cfg(feature = "config-file")]
    pub fn save_model_name(model_name: &str) -> Result<(), String> {
        let path = crate::context::memory::user_config_dir()
            .map(|d| d.join("config.toml"))
            .ok_or("Cannot locate your home directory for the config file.")?;
        Self::save_model_name_at(&path, model_name)
    }

    /// Raw TOML table edit of `path` to set `[model].name`.
    #[cfg(feature = "config-file")]
    pub fn save_model_name_at(path: &Path, model_name: &str) -> Result<(), String> {
        let (mut root, existed) = match std::fs::read_to_string(path) {
            Ok(text) => {
                let table = text.parse::<toml::Table>().map_err(|e| {
                    format!(
                        "{} is not valid TOML ({e}); fix or remove it first",
                        path.display()
                    )
                })?;
                (table, true)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (toml::Table::new(), false),
            Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
        };

        let model_table = root
            .entry("model".to_string())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        if !model_table.is_table() {
            *model_table = toml::Value::Table(toml::Table::new());
        }
        let model_table = model_table.as_table_mut().expect("ensured table");
        if model_table.get("name").and_then(toml::Value::as_str) != Some(model_name) {
            for key in [
                "tier",
                "max_context",
                "max_output",
                "temperature",
                "capabilities",
                "edit_format",
                "reasoning",
            ] {
                model_table.remove(key);
            }
        }
        model_table.insert(
            "name".to_string(),
            toml::Value::String(model_name.to_string()),
        );

        let mut out = String::new();
        if !existed {
            out.push_str(
                "# okeanos configuration\n\
                 # Secrets can also be written as {env:VAR} or {file:path}.\n\n",
            );
        }
        out.push_str(&toml::to_string_pretty(&root).map_err(|e| e.to_string())?);

        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("cannot create directory: {e}"))?;
        }
        if existed {
            let backup = path.with_extension("toml.bak");
            std::fs::copy(path, &backup).map_err(|e| format!("cannot back up: {e}"))?;
        }

        let tmp = path.with_extension("toml.tmp");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options
            .open(&tmp)
            .and_then(|mut f| f.write_all(out.as_bytes()))
            .map_err(|e| format!("cannot write: {e}"))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("cannot replace: {e}"))
    }

    /// Persist `[git] auto_fetch` to the user-level global config file without
    /// touching project config or unrelated tables.
    #[cfg(feature = "config-file")]
    pub fn save_git_auto_fetch(enabled: bool) -> Result<(), String> {
        let path = crate::context::memory::user_config_dir()
            .map(|d| d.join("config.toml"))
            .ok_or("Cannot locate your home directory for the config file.")?;
        Self::save_git_auto_fetch_at(&path, enabled)
    }

    /// Raw TOML table edit of `path` to set `[git].auto_fetch`.
    #[cfg(feature = "config-file")]
    pub fn save_git_auto_fetch_at(path: &Path, enabled: bool) -> Result<(), String> {
        let (mut root, _existed) = match std::fs::read_to_string(path) {
            Ok(text) => {
                let table = text.parse::<toml::Table>().map_err(|e| {
                    format!(
                        "{} is not valid TOML ({e}); fix or remove it first",
                        path.display()
                    )
                })?;
                (table, true)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (toml::Table::new(), false),
            Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
        };

        let git_val = root
            .entry("git".to_string())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        if !git_val.is_table() {
            *git_val = toml::Value::Table(toml::Table::new());
        }
        let git_table = git_val.as_table_mut().expect("ensured table");
        git_table.insert("auto_fetch".to_string(), toml::Value::Boolean(enabled));

        let mut out = String::new();
        if _existed {
            out.push_str(&toml::to_string_pretty(&root).map_err(|e| e.to_string())?);
        } else {
            out.push_str(
                "# okeanos configuration\n\
                 # Secrets can also be written as {env:VAR} or {file:path}.\n\n",
            );
            out.push_str(&toml::to_string_pretty(&root).map_err(|e| e.to_string())?);
        }

        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("cannot create directory: {e}"))?;
        }
        let tmp = path.with_extension("toml.tmp");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options
            .open(&tmp)
            .and_then(|mut f| f.write_all(out.as_bytes()))
            .map_err(|e| format!("cannot write: {e}"))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("cannot replace: {e}"))
    }

    /// Validate configuration values after deserialization.
    ///
    /// This is a public method so CI can gate on `okeanos config validate`
    /// without needing to load files (when using programmatic config).
    pub fn validate(&self) -> Result<(), ConfigError> {
        // Validate context section
        if let Some(ctx) = &self.context {
            if let Some(cap) = ctx.cap
                && cap == 0
            {
                return Err(ConfigError::Validation {
                    message: "context.cap must be > 0".to_string(),
                });
            }
            if let Some(max_iter) = ctx.max_iterations
                && max_iter == 0
            {
                return Err(ConfigError::Validation {
                    message: "context.max_iterations must be > 0 or unset for no limit".to_string(),
                });
            }
            if let Some(max_elapsed) = ctx.max_elapsed_sec
                && max_elapsed == 0
            {
                return Err(ConfigError::Validation {
                    message: "context.max_elapsed_sec must be > 0".to_string(),
                });
            }
        }

        // Validate UI section
        if let Some(mode) = self.ui.as_ref().and_then(|u| u.show_thinking.as_deref())
            && !matches!(mode, "collapsed" | "expanded" | "hidden")
        {
            return Err(ConfigError::Validation {
                message: format!(
                    "ui.show_thinking must be 'collapsed', 'expanded' or 'hidden', got '{mode}'"
                ),
            });
        }

        // Validate cost section
        if let Some(cost) = &self.cost {
            if let Some(session_cap) = cost.session_cap_usd
                && session_cap < 0.0
            {
                return Err(ConfigError::Validation {
                    message: "cost.session_cap_usd must be >= 0".to_string(),
                });
            }
            if let Some(per_turn) = cost.per_turn_warning_usd
                && per_turn < 0.0
            {
                return Err(ConfigError::Validation {
                    message: "cost.per_turn_warning_usd must be >= 0".to_string(),
                });
            }
            if let Some(expensive) = cost.expensive_call_confirmation_usd
                && expensive < 0.0
            {
                return Err(ConfigError::Validation {
                    message: "cost.expensive_call_confirmation_usd must be >= 0".to_string(),
                });
            }
        }

        for (model_name, model) in &self.models {
            for (field, value) in [
                ("max_context", model.max_context),
                ("max_output", model.max_output),
            ] {
                if value == Some(0) {
                    return Err(ConfigError::Validation {
                        message: format!("models.{model_name}.{field} must be > 0"),
                    });
                }
            }
            for (field, rate) in [
                ("input_per_million", model.input_per_million),
                ("output_per_million", model.output_per_million),
                ("cache_read_per_million", model.cache_read_per_million),
                ("cache_write_per_million", model.cache_write_per_million),
            ] {
                if rate.is_some_and(|rate| !rate.is_finite() || rate < 0.0) {
                    return Err(ConfigError::Validation {
                        message: format!(
                            "models.{model_name}.{field} must be a finite number >= 0"
                        ),
                    });
                }
            }
            if let Some(levels) = &model.reasoning_levels {
                validate_reasoning_levels(
                    levels,
                    &format!("models.{model_name}.reasoning_levels"),
                )?;
            }
        }

        // Validate model section
        if let Some(model) = &self.model {
            if let Some(caps) = &model.capabilities {
                if caps.max_context == Some(0) || caps.max_output == Some(0) {
                    return Err(ConfigError::Validation {
                        message: "model.capabilities.max_context and max_output must be > 0"
                            .to_string(),
                    });
                }
                if let Some(t) = &caps.tier
                    && !matches!(t.as_str(), "small" | "frontier")
                {
                    return Err(ConfigError::Validation {
                        message: format!(
                            "model.capabilities.tier must be 'small' or 'frontier', got '{t}'"
                        ),
                    });
                }
                if let Some(ef) = &caps.edit_format
                    && !matches!(ef.as_str(), "diff" | "whole_file" | "str_replace")
                {
                    return Err(ConfigError::Validation {
                        message: format!(
                            "model.capabilities.edit_format must be 'diff', 'whole_file', or 'str_replace', got '{ef}'"
                        ),
                    });
                }
            }

            // Validate tier if provided
            if let Some(tier) = &model.tier
                && !matches!(tier.as_str(), "small" | "frontier")
            {
                return Err(ConfigError::Validation {
                    message: format!("model.tier must be 'small' or 'frontier', got '{tier}'"),
                });
            }
            // Validate edit_format if provided
            if let Some(edit_format) = &model.edit_format
                && !matches!(edit_format.as_str(), "diff" | "whole_file" | "str_replace")
            {
                return Err(ConfigError::Validation {
                    message: format!(
                        "model.edit_format must be 'diff', 'whole_file', or 'str_replace', got '{edit_format}'"
                    ),
                });
            }
            if let Some(name) = model.name.as_deref() {
                let missing = self.missing_required_model_capabilities(name);
                if let Some(field) = missing.first() {
                    let (key, example) = match *field {
                        "context size" => ("max_context", "32768"),
                        _ => ("tool_calling", "false"),
                    };
                    return Err(ConfigError::Validation {
                        message: format!(
                            "model '{name}' is missing {field}; declare it under [models.\"{name}\"] with {key} = {example}"
                        ),
                    });
                }
            }
        }

        // Validate git section
        if let Some(git) = &self.git {
            if let Some(refresh) = git.refresh_secs
                && refresh == 0
            {
                return Err(ConfigError::Validation {
                    message: "git.refresh_secs must be > 0".to_string(),
                });
            }
            if let Some(timeout) = git.timeout_secs
                && timeout == 0
            {
                return Err(ConfigError::Validation {
                    message: "git.timeout_secs must be > 0".to_string(),
                });
            }
        }

        // Validate provider sections
        for (label, section) in self.providers.iter().map(|(k, p)| (k.clone(), p)) {
            if let Some(proxy) = &section.socks5_proxy {
                let url = reqwest::Url::parse(proxy).map_err(|error| ConfigError::Validation {
                    message: format!("{label}.socks5_proxy must be a valid SOCKS5 URL: {error}"),
                })?;
                if !matches!(url.scheme(), "socks5" | "socks5h") || url.host_str().is_none() {
                    return Err(ConfigError::Validation {
                        message: format!(
                            "{label}.socks5_proxy must use the socks5:// or socks5h:// scheme and include a host"
                        ),
                    });
                }
            }
            if let Some(levels) = &section.reasoning_levels {
                validate_reasoning_levels(levels, &format!("{label}.reasoning_levels"))?;
            }
            if let Some(template) = &section.reasoning_body {
                validate_reasoning_template(template, &format!("{label}.reasoning_body"))?;
                if !matches!(template, toml::Value::Table(_)) {
                    return Err(ConfigError::Validation {
                        message: format!("{label}.reasoning_body must be a table"),
                    });
                }
            }
            if let Some(fields) = &section.listing_fields {
                for (field, path) in fields {
                    if !matches!(
                        field.as_str(),
                        "display_name"
                            | "context"
                            | "max_context"
                            | "max_output"
                            | "tool_calling"
                            | "vision"
                            | "thinking"
                            | "reasoning"
                            | "reasoning_levels"
                            | "input_per_million"
                            | "output_per_million"
                            | "cache_read_per_million"
                            | "cache_write_per_million"
                    ) || path.trim().is_empty()
                    {
                        return Err(ConfigError::Validation {
                            message: format!(
                                "{label}.listing_fields.{field} must name a supported field and a non-empty response path"
                            ),
                        });
                    }
                }
            }
            if let Some(kind) = &section.kind
                && !matches!(
                    kind.as_str(),
                    "openai-compatible" | "anthropic" | "openai" | "google"
                )
            {
                return Err(ConfigError::Validation {
                    message: format!(
                        "{label}.kind must be 'openai-compatible', 'anthropic', 'openai', or 'google', got '{kind}'"
                    ),
                });
            }
            if let Some(wire) = &section.wire_api {
                if !matches!(wire.as_str(), "chat" | "responses") {
                    return Err(ConfigError::Validation {
                        message: format!(
                            "{label}.wire_api must be 'chat' or 'responses', got '{wire}'"
                        ),
                    });
                }
                if wire == "responses" && section.kind.as_deref() != Some("openai") {
                    return Err(ConfigError::Validation {
                        message: format!("{label}.wire_api = 'responses' requires kind = 'openai'"),
                    });
                }
            }
        }
        if let Some(level) = self.model.as_ref().and_then(|m| m.reasoning.as_deref())
            && level != "default"
        {
            let model_name = self
                .model
                .as_ref()
                .and_then(|model| model.name.as_deref())
                .unwrap_or("<unknown>");
            let valid = self.to_model_capabilities(None).reasoning_levels;
            if !valid.iter().any(|candidate| candidate == level) {
                return Err(ConfigError::Validation {
                    message: format!(
                        "model.reasoning '{level}' is not supported by '{model_name}'. Valid levels: {}",
                        std::iter::once("default".to_string())
                            .chain(valid)
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                });
            }
        }

        // Validate verify section
        if let Some(verify) = &self.verify {
            if verify.timeout_secs == Some(0) {
                return Err(ConfigError::Validation {
                    message: "verify.timeout_secs must be > 0".to_string(),
                });
            }
            for t in verify.tiers.iter().flatten() {
                if !matches!(t.as_str(), "small" | "mid" | "frontier") {
                    return Err(ConfigError::Validation {
                        message: format!("verify.tiers: unknown tier '{t}'"),
                    });
                }
            }
            if let Some(mode) = &verify.on_fail
                && !matches!(mode.as_str(), "report" | "retry")
            {
                return Err(ConfigError::Validation {
                    message: format!("verify.on_fail must be 'report' or 'retry', got '{mode}'"),
                });
            }
            if verify.retry_after == Some(0) {
                return Err(ConfigError::Validation {
                    message: "verify.retry_after must be > 0".to_string(),
                });
            }
            if let Some(k) = verify.candidates
                && !(1..=5).contains(&k)
            {
                return Err(ConfigError::Validation {
                    message: format!("verify.candidates must be between 1 and 5, got {k}"),
                });
            }
        }

        for (index, check) in self.checks.iter().enumerate() {
            crate::harness::checks::validate(check, index)
                .map_err(|message| ConfigError::Validation { message })?;
        }

        for (id, o) in &self.models {
            let bad = |what: String| ConfigError::Validation {
                message: format!("models.\"{id}\": {what}"),
            };
            if let Some(t) = &o.tier
                && t.parse::<ModelTier>().is_err()
            {
                return Err(bad(format!("unknown tier '{t}'")));
            }
            if let Some(f) = &o.edit_format
                && f.parse::<EditFormat>().is_err()
            {
                return Err(bad(format!("unknown edit_format '{f}'")));
            }
            if let Some(t) = o.temperature
                && !(0.0..=2.0).contains(&t)
            {
                return Err(bad(format!("temperature must be in [0, 2], got {t}")));
            }
            if o.tool_output_cap == Some(0) {
                return Err(bad("tool_output_cap must be > 0".to_string()));
            }
            if o.max_parallel_tools == Some(0) {
                return Err(bad("max_parallel_tools must be > 0".to_string()));
            }
            for t in o.verify_tiers.iter().flatten() {
                if !matches!(t.as_str(), "small" | "mid" | "frontier") {
                    return Err(bad(format!("verify_tiers: unknown tier '{t}'")));
                }
            }
        }

        // Validate compaction section
        if let Some(compaction) = &self.compaction {
            if let Some(trigger) = compaction.trigger_ratio
                && !(0.0 < trigger && trigger <= 1.0)
            {
                return Err(ConfigError::Validation {
                    message: "compaction.trigger_ratio must be in (0, 1]".to_string(),
                });
            }
            if let Some(target) = compaction.target_ratio
                && !(0.0 < target && target <= 1.0)
            {
                return Err(ConfigError::Validation {
                    message: "compaction.target_ratio must be in (0, 1]".to_string(),
                });
            }
            if let Some(preserve) = compaction.preserve_recent_tokens
                && preserve == 0
            {
                return Err(ConfigError::Validation {
                    message: "compaction.preserve_recent_tokens must be > 0".to_string(),
                });
            }
            if let Some(strategy) = &compaction.strategy
                && !matches!(strategy.as_str(), "basic" | "agentic" | "auto")
            {
                return Err(ConfigError::Validation {
                    message: "compaction.strategy must be 'basic', 'agentic', or 'auto'"
                        .to_string(),
                });
            }
            // Validate OpenAI Responses native version
            if let Some(version) = &compaction.providers.openai_responses.native_version
                && !matches!(version.as_str(), "v1" | "v2")
            {
                return Err(ConfigError::Validation {
                    message:
                        "compaction.providers.openai_responses.native_version must be 'v1' or 'v2'"
                            .to_string(),
                });
            }
            // Validate Anthropic compaction type
            if let Some(ctype) = &compaction.providers.anthropic.compaction_type
                && !matches!(ctype.as_str(), "on_demand" | "threshold")
            {
                return Err(ConfigError::Validation {
                    message: "compaction.providers.anthropic.compaction_type must be 'on_demand' or 'threshold'".to_string(),
                });
            }
            // Validate model overrides
            for (model_name, override_) in &compaction.model_overrides {
                if let Some(strategy) = &override_.strategy
                    && !matches!(strategy.as_str(), "basic" | "agentic" | "auto")
                {
                    return Err(ConfigError::Validation {
                        message: format!(
                            "compaction.model_overrides.{model_name}.strategy must be 'basic', 'agentic', or 'auto'"
                        ),
                    });
                }
                if let Some(preserve) = override_.preserve_recent_tokens
                    && preserve == 0
                {
                    return Err(ConfigError::Validation {
                        message: format!(
                            "compaction.model_overrides.{model_name}.preserve_recent_tokens must be > 0"
                        ),
                    });
                }
            }
        }

        // Validate rotation section
        if let Some(rotation) = &self.rotation {
            if let Some(size) = rotation.max_file_size_mb
                && size == 0
            {
                return Err(ConfigError::Validation {
                    message: "rotation.max_file_size_mb must be > 0".to_string(),
                });
            }
            if let Some(comp) = &rotation.compression
                && !matches!(comp.as_str(), "zstd" | "gzip")
            {
                return Err(ConfigError::Validation {
                    message:
                        "rotation.compression must be 'gzip' ('zstd' is accepted but deprecated)"
                            .to_string(),
                });
            }
            if let Some(interval) = rotation.background_worker_interval_sec
                && interval == 0
            {
                return Err(ConfigError::Validation {
                    message: "rotation.background_worker_interval_sec must be > 0".to_string(),
                });
            }
        }

        // Validate tool_cache section
        if let Some(tool_cache) = &self.tool_cache {
            if let Some(ttl) = tool_cache.default_ttl_secs
                && ttl == 0
            {
                return Err(ConfigError::Validation {
                    message: "tool_cache.default_ttl_secs must be > 0".to_string(),
                });
            }
            if let Some(max_entries) = tool_cache.max_entries
                && max_entries == 0
            {
                return Err(ConfigError::Validation {
                    message: "tool_cache.max_entries must be > 0".to_string(),
                });
            }
        }

        if let Some(mode) = self.permissions.as_ref().and_then(|p| p.sandbox.as_deref()) {
            mode.parse::<crate::tool::sandbox::SandboxMode>()
                .map_err(|message| ConfigError::Validation {
                    message: format!("permissions.sandbox: {message}"),
                })?;
        }

        if let Some(p) = &self.permissions {
            crate::harness::rules::Rules::parse(
                p.deny.as_deref().unwrap_or_default(),
                p.ask.as_deref().unwrap_or_default(),
                p.allow.as_deref().unwrap_or_default(),
            )
            .map_err(|message| ConfigError::Validation {
                message: format!("permissions: {message}"),
            })?;
            if let Some(mode) = p.mode.as_deref() {
                mode.parse::<crate::harness::policy::PermissionMode>()
                    .map_err(|message| ConfigError::Validation {
                        message: format!("permissions.mode: {message}"),
                    })?;
            }
            for entry in p.env_allowlist.iter().flatten() {
                crate::tool::run_env::validate_entry(entry).map_err(|message| {
                    ConfigError::Validation {
                        message: format!("permissions.env_allowlist: {message}"),
                    }
                })?;
            }
        }

        // Validate memory section
        if let Some(memory) = &self.memory {
            if memory.max_instruction_bytes == Some(0) {
                return Err(ConfigError::Validation {
                    message: "memory.max_instruction_bytes must be > 0".to_string(),
                });
            }
            if memory.max_index_lines == Some(0) {
                return Err(ConfigError::Validation {
                    message: "memory.max_index_lines must be > 0".to_string(),
                });
            }
        }

        Ok(())
    }

    /// Convert config sections to ModelCapabilities, with fallback to known model defaults.
    /// If `api_key` is provided and no explicit capabilities are set, attempts to discover
    /// model metadata from OpenRouter (async version recommended for discovery).
    pub fn to_model_capabilities(&self, _api_key: Option<&str>) -> ModelCapabilities {
        let classification = self
            .model
            .as_ref()
            .and_then(|m| m.name.as_deref())
            .map(crate::model::classify_model);
        self.build_capabilities(classification)
    }

    /// Layering: tier defaults < bundled catalog < provider listing <
    /// `[model.capabilities]` < `[models."<id>"]`. CLI flags are applied by the caller.
    fn build_capabilities(
        &self,
        classification: Option<crate::model::ModelClassification>,
    ) -> ModelCapabilities {
        let mut caps = self.build_capabilities_base(classification);
        if let Some(name) = self.model.as_ref().and_then(|m| m.name.as_deref()) {
            if let Some((_, o)) = self.model_override(name) {
                if let Some(t) = o.tier.as_deref().and_then(|t| t.parse::<ModelTier>().ok()) {
                    caps.tier = t;
                    if o.edit_format.is_none() {
                        caps.edit_format = EditFormat::default_for_tier(t);
                    }
                }
                if let Some(ef) = o.edit_format.as_deref().and_then(|e| e.parse().ok()) {
                    caps.edit_format = ef;
                }
                if let Some(v) = o.max_context {
                    caps.max_context = v;
                }
                if let Some(v) = o.max_output {
                    caps.max_output = v;
                }
                if let Some(v) = o.tool_calling {
                    caps.tool_calling = v;
                }
                if let Some(v) = o.vision {
                    caps.vision = v;
                }
                if let Some(v) = o.thinking {
                    caps.thinking = v;
                }
                if o.native_tools == Some(false) {
                    caps.tool_calling = false;
                }
            }
            if !self.has_explicit_tier(name) {
                let (_, model_id) = crate::model::registry::resolve(self, name);
                let listed_rate = self
                    .provider_section_for_model(name)
                    .and_then(|provider| {
                        let kind =
                            crate::model::registry::ProviderKind::parse(provider.kind.as_deref());
                        let base = provider
                            .base_url
                            .as_deref()
                            .unwrap_or_else(|| kind.default_base_url());
                        crate::model::list::cached_entry(base, &model_id)
                    })
                    .and_then(|entry| entry.output_per_million)
                    // A zero from a gateway or proxy listing says nothing about the model's
                    // price, so it must not hide the catalog rate.
                    .filter(|rate| *rate > 0.0);
                let catalog_rate = crate::model::catalog::pricing(&model_id)
                    .map(|pricing| pricing.output_per_million);
                let configured_rate = self
                    .model_override(name)
                    .and_then(|(_, value)| value.output_per_million);
                let output_rate = configured_rate
                    .or(listed_rate)
                    .or(catalog_rate)
                    .unwrap_or(0.0);
                let tier = crate::model::catalog::tier_for_capabilities(
                    caps.max_context,
                    caps.tool_calling,
                    output_rate,
                    crate::model::catalog::coding_percentile(&model_id),
                );
                if caps.edit_format == EditFormat::default_for_tier(caps.tier) {
                    caps.edit_format = EditFormat::default_for_tier(tier);
                }
                caps.tier = tier;
            }
        }
        caps
    }

    /// Whether the user pinned a tier (`model.tier`, `model.capabilities.tier` or
    /// `[models."<id>"].tier`), which disables learned tier adjustment.
    pub fn has_explicit_tier(&self, model_name: &str) -> bool {
        let m = self.model.as_ref();
        m.is_some_and(|m| {
            m.tier.is_some() || m.capabilities.as_ref().is_some_and(|c| c.tier.is_some())
        }) || self
            .model_override(model_name)
            .is_some_and(|(_, o)| o.tier.is_some())
    }

    /// The `[models."<id>"]` entry for `name`: exact id first, then the most
    /// specific matching glob. Also tries the id without a `provider/` prefix.
    pub fn model_override(&self, name: &str) -> Option<(&str, &ModelOverride)> {
        let bare = name.rsplit_once('/').map(|(_, m)| m);
        let candidates = [Some(name), bare];
        for c in candidates.into_iter().flatten() {
            if let Some((k, v)) = self.models.get_key_value(c) {
                return Some((k.as_str(), v));
            }
        }
        self.models
            .iter()
            .filter(|(pat, _)| {
                candidates
                    .iter()
                    .flatten()
                    .any(|c| crate::harness::rules::wildcard_match(pat, c, true))
            })
            .max_by_key(|(pat, _)| pat.chars().filter(|c| *c != '*' && *c != '?').count())
            .map(|(k, v)| (k.as_str(), v))
    }

    pub fn missing_required_model_capabilities(&self, name: &str) -> Vec<&'static str> {
        let (_, model_id) = crate::model::registry::resolve(self, name);
        let section = self.provider_section_for_model(name);
        let listed = section.and_then(|provider| {
            let kind = crate::model::registry::ProviderKind::parse(provider.kind.as_deref());
            let base = provider
                .base_url
                .as_deref()
                .unwrap_or_else(|| kind.default_base_url());
            crate::model::list::cached_entry(base, &model_id)
        });
        let catalog = crate::model::catalog::lookup(&model_id);
        let bundled_known = is_known_model(name) || is_known_model(&model_id);
        let explicit = self
            .model
            .as_ref()
            .and_then(|model| model.capabilities.as_ref());
        let override_ = self.model_override(name).map(|(_, value)| value);
        let section_model = self.model.as_ref();

        let context_known = bundled_known
            || catalog.is_some_and(|entry| entry.context > 0)
            || listed.as_ref().and_then(|entry| entry.context).is_some()
            || explicit
                .and_then(|caps| caps.max_context)
                .is_some_and(|v| v > 0)
            || section_model
                .and_then(|model| model.max_context)
                .is_some_and(|v| v > 0)
            || override_
                .and_then(|value| value.max_context)
                .is_some_and(|v| v > 0);
        let tools_known = bundled_known
            || catalog.is_some()
            || listed
                .as_ref()
                .and_then(|entry| entry.tool_calling)
                .is_some()
            || explicit.and_then(|caps| caps.tool_calling).is_some()
            || override_.and_then(|value| value.tool_calling).is_some();

        let mut missing = Vec::new();
        if !context_known {
            missing.push("context size");
        }
        if !tools_known {
            missing.push("tool support");
        }
        missing
    }

    fn provider_section_for_model(&self, name: &str) -> Option<&ProviderSection> {
        name.split_once('/')
            .and_then(|(provider, _)| self.providers.get(provider))
    }

    /// Provider-specific request-body template for the selected model.
    pub fn reasoning_body_for_model(&self, name: &str) -> Option<serde_json::Value> {
        let section = name
            .split_once('/')
            .and_then(|(provider, _)| self.providers.get(provider))?;
        section
            .reasoning_body
            .as_ref()
            .and_then(|value| serde_json::to_value(value).ok())
    }

    /// Layering: tier defaults < catalog < provider listing < model settings.
    fn build_capabilities_base(
        &self,
        classification: Option<crate::model::ModelClassification>,
    ) -> ModelCapabilities {
        let model = self.model.as_ref();
        let explicit_tier = model
            .and_then(|m| m.tier.as_deref())
            .and_then(|t| t.parse::<ModelTier>().ok());
        let tier = explicit_tier
            .or(classification.as_ref().map(|c| c.tier))
            .unwrap_or(ModelTier::Frontier);
        let mut caps = crate::model::default_capabilities_for_tier(tier);

        let Some(model) = model else {
            return caps;
        };

        if let Some(name) = &model.name {
            let model_id = crate::model::registry::resolve(self, name).1;
            let catalog_entry = crate::model::catalog::lookup(&model_id);
            let provider_section = self.provider_section_for_model(name);
            let listed_entry = provider_section.and_then(|provider| {
                let kind = crate::model::registry::ProviderKind::parse(provider.kind.as_deref());
                let base = provider
                    .base_url
                    .as_deref()
                    .unwrap_or_else(|| kind.default_base_url());
                crate::model::list::cached_entry(base, &model_id)
            });
            if let Some(entry) = catalog_entry {
                caps.max_context = entry.context;
                caps.max_output = entry.max_output;
                caps.tool_calling = entry.tool_calling;
                caps.thinking = entry.reasoning;
                caps.vision = entry.vision;
            } else if explicit_tier.is_none()
                && classification.as_ref().is_some_and(|c| c.confidence < 0.5)
            {
                // Unknown model: never assume a reasoning channel exists.
                caps.thinking = false;
            }
            if let Some(entry) = listed_entry {
                if let Some(v) = entry.context {
                    caps.max_context = v;
                }
                if let Some(v) = entry.max_output {
                    caps.max_output = v;
                }
                if let Some(v) = entry.tool_calling {
                    caps.tool_calling = v;
                }
                if let Some(v) = entry.reasoning {
                    caps.thinking = v;
                }
                if let Some(v) = entry.vision {
                    caps.vision = v;
                }
                if explicit_tier.is_none() {
                    let output_price = entry
                        .output_per_million
                        .filter(|rate| *rate > 0.0)
                        .or_else(|| {
                            catalog_entry
                                .and_then(|catalog| catalog.pricing())
                                .map(|p| p.output_per_million)
                        })
                        .unwrap_or(0.0);
                    caps.tier = crate::model::catalog::tier_for_capabilities(
                        caps.max_context,
                        caps.tool_calling,
                        output_price,
                        catalog_entry.and_then(|catalog| catalog.coding_percentile),
                    );
                    caps.edit_format = EditFormat::default_for_tier(caps.tier);
                }
            }
        }

        if let Some(c) = &model.capabilities {
            if let Some(v) = c.tool_calling {
                caps.tool_calling = v;
            }
            if let Some(v) = c.structured_output {
                caps.structured_output = v;
            }
            if let Some(v) = c.thinking {
                caps.thinking = v;
            }
            if let Some(v) = c.max_context {
                caps.max_context = v;
            }
            if let Some(v) = c.max_output {
                caps.max_output = v;
            }
            if let Some(v) = c.temperature_supported {
                caps.temperature_supported = v;
            }
            if let Some(v) = c.vision {
                caps.vision = v;
            }
            if let Some(t) = &c.tier
                && let Ok(parsed_tier) = t.parse::<ModelTier>()
            {
                caps.tier = parsed_tier;
            }
            if let Some(ef) = &c.edit_format
                && let Ok(parsed) = ef.parse::<EditFormat>()
            {
                caps.edit_format = parsed;
            }
        }

        if let Some(v) = model.max_context {
            caps.max_context = v;
        }
        if let Some(v) = model.max_output {
            caps.max_output = v;
        }
        if let Some(ef) = &model.edit_format
            && let Ok(parsed) = ef.parse::<EditFormat>()
        {
            caps.edit_format = parsed;
        }

        let name = model.name.as_deref().unwrap_or_default();
        let (_, model_id) = crate::model::registry::resolve(self, name);
        let provider_section = name
            .split_once('/')
            .and_then(|(provider, _)| self.providers.get(provider));
        let reasoning_levels = self
            .model_override(name)
            .and_then(|(_, value)| value.reasoning_levels.clone())
            .or_else(|| provider_section.and_then(|section| section.reasoning_levels.clone()))
            .or_else(|| {
                let section = provider_section?;
                let kind = crate::model::registry::ProviderKind::parse(section.kind.as_deref());
                let base_url = section
                    .base_url
                    .as_deref()
                    .unwrap_or_else(|| kind.default_base_url());
                crate::model::list::cached_entry(base_url, &model_id)?.reasoning_levels
            })
            .unwrap_or_default();
        caps.reasoning_levels = reasoning_levels;

        caps
    }

    /// Async version that uses OpenRouter discovery when API key is available.
    pub async fn to_model_capabilities_async(&self, api_key: Option<&str>) -> ModelCapabilities {
        let classification = match self.model.as_ref().and_then(|m| m.name.as_deref()) {
            Some(name) => Some(crate::model::discover_and_classify(name, api_key).await),
            None => None,
        };
        self.build_capabilities(classification)
    }

    /// Load the agent registry from project and user directories.
    /// Uses the agents section config if available, otherwise defaults.
    #[cfg(feature = "config-file")]
    pub fn load_agent_registry(
        &self,
        tool_registry: Arc<crate::tool::ToolRegistry>,
    ) -> Result<AgentRegistry, ConfigError> {
        let agents_section = self.agents.as_ref();

        let project_dir = agents_section
            .and_then(|a| a.project_dir.as_deref())
            .map(PathBuf::from)
            .or_else(|| {
                if self.project_trust.is_untrusted() {
                    None
                } else {
                    file_load::discover_project_agents_dir(None)
                }
            });

        let user_dir = agents_section
            .and_then(|a| a.user_dir.as_deref())
            .map(|s| shellexpand::tilde(s).into_owned())
            .map(PathBuf::from)
            .or_else(file_load::discover_user_agents_dir);

        Ok(
            AgentRegistry::load(project_dir.as_deref(), user_dir.as_deref())?
                .with_tool_registry(tool_registry),
        )
    }
}

#[cfg(all(test, feature = "config-file"))]
mod tests {
    use super::*;
    use crate::config::secret::substitute;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn next_id() -> u64 {
        COUNTER.fetch_add(1, Ordering::Relaxed)
    }

    /// Create a unique temp directory for this test invocation.
    fn tmp_dir() -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "okeanos-config-test-{}-{}",
            std::process::id(),
            next_id()
        ))
    }

    fn write_file(path: &std::path::Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("failed to create test parent dir");
        }
        std::fs::write(path, content).expect("failed to write test file");
    }

    #[test]
    fn fallback_ablation_settings_preserve_defaults() {
        let defaults = Config::default().react_fallback_config();
        assert!(defaults.enabled);
        assert!(defaults.normalize_tool_calls);

        let config: Config =
            toml::from_str("[fallback]\nenabled = false\nnormalize_tool_calls = false\n").unwrap();
        let fallback = config.react_fallback_config();
        assert!(!fallback.enabled);
        assert!(!fallback.normalize_tool_calls);
        assert_eq!(fallback.max_retries_per_turn, 1);
    }

    #[test]
    fn per_model_capabilities_override_model_capabilities() {
        let config: Config = toml::from_str(
            r#"
[model]
name = "gateway-model"
[model.capabilities]
max_context = 40000
tool_calling = false
vision = false
thinking = false
[models."gateway-model"]
max_context = 64000
tool_calling = true
vision = true
thinking = true
"#,
        )
        .unwrap();
        config.validate().unwrap();
        let capabilities = config.to_model_capabilities(None);
        assert_eq!(capabilities.max_context, 64_000);
        assert!(capabilities.tool_calling);
        assert!(capabilities.vision);
        assert!(capabilities.thinking);
    }

    #[test]
    fn test_substitute_env_var_present() {
        unsafe {
            std::env::set_var("OKEANOS_TEST_ENV", "secret-value");
        }
        let result = substitute("{env:OKEANOS_TEST_ENV}", "provider.api_key");
        unsafe {
            std::env::remove_var("OKEANOS_TEST_ENV");
        }
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "secret-value");
    }

    #[test]
    fn test_substitute_env_var_missing_fails_closed() {
        unsafe {
            std::env::remove_var("OKEANOS_TEST_DOES_NOT_EXIST");
        }
        let result = substitute("{env:OKEANOS_TEST_DOES_NOT_EXIST}", "provider.api_key");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("missing required secret 'OKEANOS_TEST_DOES_NOT_EXIST'"));
        assert!(err.contains("config key 'provider.api_key'"));
    }

    #[test]
    fn test_substitute_file_present() {
        let dir = tmp_dir();
        let secret_path = dir.join("secret.txt");
        write_file(&secret_path, "super-secret-key\n");
        let result = substitute(
            &format!("{{file:{}}}", secret_path.display()),
            "provider.api_key",
        );
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "super-secret-key");
    }

    #[test]
    fn test_substitute_file_missing_fails_closed() {
        let result = substitute(
            "{file:/tmp/okeanos-does-not-exist-secret}",
            "provider.api_key",
        );
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("cannot read secret file"));
    }

    #[test]
    fn test_substitute_file_empty_fails_closed() {
        let dir = tmp_dir();
        let empty_path = dir.join("empty.txt");
        write_file(&empty_path, "");
        let result = substitute(
            &format!("{{file:{}}}", empty_path.display()),
            "provider.api_key",
        );
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("is empty"));
    }

    #[test]
    fn test_substitute_literal_braces_preserved() {
        let result = substitute("no braces here", "key");
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "no braces here");

        let result = substitute("literal {foo} not a ref", "key");
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "literal {foo} not a ref");

        let result = substitute("unmatched {brace", "key");
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "unmatched {brace");
    }

    #[test]
    fn test_substitute_preserves_non_ascii_literals() {
        assert_eq!(
            substitute("C:/Users/José/{x} ünï", "key").unwrap(),
            "C:/Users/José/{x} ünï"
        );
    }

    #[test]
    fn test_substitute_multiple_refs_in_one_string() {
        unsafe {
            std::env::set_var("OKEANOS_HOST", "example.com");
        }
        unsafe {
            std::env::set_var("OKEANOS_PORT", "443");
        }
        let result = substitute(
            "https://{env:OKEANOS_HOST}:{env:OKEANOS_PORT}",
            "provider.base_url",
        );
        unsafe {
            std::env::remove_var("OKEANOS_HOST");
        }
        unsafe {
            std::env::remove_var("OKEANOS_PORT");
        }
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "https://example.com:443");
    }

    #[cfg(feature = "config-file")]
    mod file_tests {
        use super::*;

        #[test]
        fn test_load_empty_config_valid() {
            let config = Config::load_from_raw(None, None).expect("empty config should load");
            assert!(config.model.is_none());
            assert!(config.providers.is_empty());
        }

        #[test]
        fn legacy_provider_config_fails_with_migration_guidance() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.toml");
            std::fs::write(&path, "[provider]\nkind = \"openai-compatible\"\n").unwrap();
            let error = Config::load_from_raw(Some(&path), None)
                .unwrap_err()
                .to_string();
            assert!(error.contains("legacy [provider]"));
            assert!(error.contains("[providers.default]"));
            assert!(error.contains("prefix model.name"));
        }

        #[test]
        fn saving_changed_model_removes_old_settings_but_preserves_overrides_and_secrets() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.toml");
            let original = r#"
[model]
name = "gateway/old"
tier = "small"
max_context = 8192
max_output = 1024
temperature = 0.2
edit_format = "whole_file"
reasoning = "high"
skills_dir = "skills"
[model.capabilities]
max_context = 8192
tool_calling = false
[providers.gateway]
api_key = "{env:TEST_KEY}"
[models."gateway/new"]
max_context = 64000
tool_calling = true
[ui]
theme = "light"
"#;
            std::fs::write(&path, original).unwrap();
            Config::save_model_name_at(&path, "gateway/old").unwrap();
            let same: toml::Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
            assert_eq!(same["model"]["reasoning"].as_str(), Some("high"));
            Config::save_model_name_at(&path, "gateway/new").unwrap();
            let changed: toml::Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
            let model = changed["model"].as_table().unwrap();
            assert_eq!(model["name"].as_str(), Some("gateway/new"));
            assert_eq!(model["skills_dir"].as_str(), Some("skills"));
            for key in [
                "tier",
                "max_context",
                "max_output",
                "temperature",
                "edit_format",
                "reasoning",
                "capabilities",
            ] {
                assert!(
                    !model.contains_key(key),
                    "{key} must not carry to the new model"
                );
            }
            assert_eq!(
                changed["providers"]["gateway"]["api_key"].as_str(),
                Some("{env:TEST_KEY}")
            );
            assert_eq!(
                changed["models"]["gateway/new"]["max_context"].as_integer(),
                Some(64000)
            );
            assert_eq!(changed["ui"]["theme"].as_str(), Some("light"));
        }

        #[test]
        fn test_load_invalid_toml_rejected() {
            let dir = tmp_dir();
            let bad_path = dir.join("bad.toml");
            write_file(&bad_path, "this is not = valid toml [[[");
            let result = Config::load_from_raw(None, Some(&bad_path));
            assert!(result.is_err());
            let err = result.unwrap_err().to_string();
            assert!(err.contains("invalid TOML"));
        }

        #[test]
        fn test_load_project_overrides_global() {
            let dir = tmp_dir();
            let global_path = dir.join("global.toml");
            let project_path = dir.join("okeanos.toml");
            write_file(
                &global_path,
                r#"
[providers.global]
kind = "openai-compatible"
base_url = "https://global.example.com"
api_key = "{env:OKEANOS_GLOBAL_KEY}"

[context]
cap = 4096
max_iterations = 10
"#,
            );
            write_file(
                &project_path,
                r#"
[providers.global]
base_url = "https://project.example.com"

[context]
cap = 8192
"#,
            );
            unsafe {
                std::env::set_var("OKEANOS_GLOBAL_KEY", "gk");
            }
            let config = Config::load_from_raw(Some(&global_path), Some(&project_path))
                .expect("layered config should load");
            unsafe {
                std::env::remove_var("OKEANOS_GLOBAL_KEY");
            }

            // project overrides global for base_url
            assert_eq!(
                config
                    .providers
                    .get("global")
                    .and_then(|p| p.base_url.as_deref()),
                Some("https://project.example.com")
            );
            // global value preserved where project doesn't override
            assert_eq!(
                config
                    .providers
                    .get("global")
                    .and_then(|p| p.kind.as_deref()),
                Some("openai-compatible")
            );
            // env var was set, so the secret reference is substituted to its value
            assert_eq!(
                config
                    .providers
                    .get("global")
                    .and_then(|p| p.api_key.as_deref()),
                Some("gk")
            );
            // project overrides cap
            assert_eq!(config.context.as_ref().and_then(|c| c.cap), Some(8192));
            // global max_iterations preserved
            assert_eq!(
                config.context.as_ref().and_then(|c| c.max_iterations),
                Some(10)
            );
        }

        #[test]
        fn test_load_missing_secret_fails_closed() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[providers.default]
api_key = "{env:OKEANOS_MISSING_SECRET_12345}"
"#,
            );
            unsafe {
                std::env::remove_var("OKEANOS_MISSING_SECRET_12345");
            }
            let result = Config::load_from_raw(None, Some(&path));
            assert!(result.is_err());
            let err = result.unwrap_err().to_string();
            assert!(err.contains("missing required secret 'OKEANOS_MISSING_SECRET_12345'"));
        }

        #[test]
        fn test_load_file_secret() {
            let dir = tmp_dir();
            let secret_path = dir.join("key.txt");
            write_file(&secret_path, "sk-file-secret\n");
            let config_path = dir.join("config.toml");
            write_file(
                &config_path,
                &format!(
                    r#"
[providers.default]
api_key = '{{file:{}}}'
"#,
                    secret_path.display()
                ),
            );
            let config =
                Config::load_from_raw(None, Some(&config_path)).expect("file secret should load");
            assert_eq!(
                config
                    .providers
                    .get("default")
                    .and_then(|p| p.api_key.as_deref()),
                Some("sk-file-secret")
            );
        }

        #[test]
        fn test_discover_global_config_uses_xdg() {
            let dir = tmp_dir();
            let config_dir = dir.join(".config");
            std::fs::create_dir_all(config_dir.join("okeanos")).unwrap();
            write_file(
                &config_dir.join("okeanos").join("config.toml"),
                "[provider]\nkind = \"xdg\"\n",
            );
            unsafe {
                std::env::set_var("XDG_CONFIG_HOME", config_dir.to_str().unwrap());
            }
            let found = discover_global_config();
            unsafe {
                std::env::remove_var("XDG_CONFIG_HOME");
            }
            assert!(found.is_some());
            assert!(found.unwrap().ends_with(".config/okeanos/config.toml"));
        }

        #[test]
        fn test_discover_project_config_from_root() {
            let dir = tmp_dir();
            let project_root = dir.join("project");
            let subdir = project_root.join("subdir");
            std::fs::create_dir_all(&subdir).unwrap();
            write_file(
                &project_root.join("okeanos.toml"),
                "[provider]\nkind = \"test\"\n",
            );
            write_file(&project_root.join(".git"), ""); // marker file

            let found = discover_project_config(Some(&subdir));
            assert!(found.is_some());
            assert_eq!(found.unwrap(), project_root.join("okeanos.toml"));
        }

        #[test]
        fn test_validation_context_cap_zero_fails() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[context]
cap = 0
"#,
            );
            let config = Config::load_from_raw(None, Some(&path)).expect("load_raw should succeed");
            let err = config.validate().unwrap_err();
            assert!(err.to_string().contains("context.cap must be > 0"));
        }

        #[test]
        fn test_validation_context_max_iterations_zero_fails() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[context]
max_iterations = 0
"#,
            );
            let config = Config::load_from_raw(None, Some(&path)).expect("load_raw should succeed");
            let err = config.validate().unwrap_err();
            assert!(
                err.to_string()
                    .contains("context.max_iterations must be > 0 or unset for no limit")
            );
        }

        #[test]
        fn deprecated_zstd_rotation_settings_load_with_warnings() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[rotation]
compression = "zstd"
zstd_level = 19
zstd_long_distance_matching = false
"#,
            );
            let config = Config::load_from_raw(None, Some(&path)).expect("load_raw should succeed");
            config
                .validate()
                .expect("deprecated settings still validate");
            let warnings = config.rotation.as_ref().unwrap().deprecation_warnings();
            assert_eq!(warnings.len(), 3, "{warnings:?}");
            assert!(warnings[0].contains("written as gzip"));

            let gzip = RotationSection {
                compression: Some("gzip".into()),
                ..Default::default()
            };
            assert!(gzip.deprecation_warnings().is_empty());
        }

        #[test]
        fn test_validation_unknown_rotation_compression_fails() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[rotation]
compression = "brotli"
"#,
            );
            let config = Config::load_from_raw(None, Some(&path)).expect("load_raw should succeed");
            let err = config.validate().unwrap_err();
            assert!(
                err.to_string()
                    .contains("rotation.compression must be 'gzip'")
            );
        }

        #[test]
        fn test_validation_context_max_elapsed_sec_zero_fails() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[context]
max_elapsed_sec = 0
"#,
            );
            let config = Config::load_from_raw(None, Some(&path)).expect("load_raw should succeed");
            let err = config.validate().unwrap_err();
            assert!(
                err.to_string()
                    .contains("context.max_elapsed_sec must be > 0")
            );
        }

        #[test]
        fn test_validation_cost_session_cap_negative_fails() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[cost]
session_cap_usd = -1.0
"#,
            );
            let config = Config::load_from_raw(None, Some(&path)).expect("load_raw should succeed");
            let err = config.validate().unwrap_err();
            assert!(
                err.to_string()
                    .contains("cost.session_cap_usd must be >= 0")
            );
        }

        #[test]
        fn test_validation_cost_per_turn_warning_negative_fails() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[cost]
per_turn_warning_usd = -0.5
"#,
            );
            let config = Config::load_from_raw(None, Some(&path)).expect("load_raw should succeed");
            let err = config.validate().unwrap_err();
            assert!(
                err.to_string()
                    .contains("cost.per_turn_warning_usd must be >= 0")
            );
        }

        #[test]
        fn test_validation_ui_show_thinking() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            for mode in ["collapsed", "expanded", "hidden"] {
                write_file(&path, &format!("[ui]\nshow_thinking = \"{mode}\"\n"));
                let config = Config::load_from_raw(None, Some(&path)).expect("load_raw");
                config.validate().expect("valid mode");
            }
            write_file(&path, "[ui]\nshow_thinking = \"open\"\n");
            let config = Config::load_from_raw(None, Some(&path)).expect("load_raw");
            let err = config.validate().unwrap_err();
            assert!(
                err.to_string().contains("ui.show_thinking must be"),
                "{err}"
            );
        }

        #[test]
        fn test_validation_model_tier_invalid_fails() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[model]
tier = "invalid"
"#,
            );
            let config = Config::load_from_raw(None, Some(&path)).expect("load_raw should succeed");
            let err = config.validate().unwrap_err();
            assert!(
                err.to_string()
                    .contains("model.tier must be 'small' or 'frontier'")
            );
        }

        #[test]
        fn test_validation_model_tier_small_ok() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[model]
tier = "small"
"#,
            );
            let config = Config::load_from_raw(None, Some(&path)).expect("valid tier should load");
            assert_eq!(
                config.model.as_ref().and_then(|m| m.tier.as_deref()),
                Some("small")
            );
        }

        #[test]
        fn test_validation_model_tier_frontier_ok() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[model]
tier = "frontier"
"#,
            );
            let config = Config::load_from_raw(None, Some(&path)).expect("valid tier should load");
            assert_eq!(
                config.model.as_ref().and_then(|m| m.tier.as_deref()),
                Some("frontier")
            );
        }

        #[test]
        fn test_validation_model_edit_format_invalid_fails() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[model]
edit_format = "invalid"
"#,
            );
            let config = Config::load_from_raw(None, Some(&path)).expect("load_raw should succeed");
            let err = config.validate().unwrap_err();
            assert!(
                err.to_string()
                    .contains("model.edit_format must be 'diff', 'whole_file', or 'str_replace'")
            );
        }

        #[test]
        fn test_validation_model_edit_format_diff_ok() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[model]
edit_format = "diff"
"#,
            );
            let config =
                Config::load_from_raw(None, Some(&path)).expect("valid edit_format should load");
            assert_eq!(
                config.model.as_ref().and_then(|m| m.edit_format.as_deref()),
                Some("diff")
            );
        }

        #[test]
        fn test_validation_model_edit_format_whole_file_ok() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[model]
edit_format = "whole_file"
"#,
            );
            let config =
                Config::load_from_raw(None, Some(&path)).expect("valid edit_format should load");
            assert_eq!(
                config.model.as_ref().and_then(|m| m.edit_format.as_deref()),
                Some("whole_file")
            );
        }

        #[test]
        fn test_validation_model_edit_format_str_replace_ok() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[model]
edit_format = "str_replace"
"#,
            );
            let config =
                Config::load_from_raw(None, Some(&path)).expect("valid edit_format should load");
            assert_eq!(
                config.model.as_ref().and_then(|m| m.edit_format.as_deref()),
                Some("str_replace")
            );
        }

        #[test]
        fn test_validation_provider_kind_invalid_fails() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[providers.default]
kind = "invalid"
"#,
            );
            let config = Config::load_from_raw(None, Some(&path)).expect("load_raw should succeed");
            let err = config.validate().unwrap_err();
            assert!(
                err.to_string()
                    .contains("default.kind must be 'openai-compatible'")
            );
        }

        #[test]
        fn test_validation_provider_kind_openai_compatible_ok() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[providers.default]
kind = "openai-compatible"
"#,
            );
            let config = Config::load_from_raw(None, Some(&path)).expect("valid kind should load");
            assert_eq!(
                config
                    .providers
                    .get("default")
                    .and_then(|p| p.kind.as_deref()),
                Some("openai-compatible")
            );
        }

        #[test]
        fn test_skills_dir_in_model_section() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[model]
skills_dir = ".okeanos/skills"
"#,
            );
            let config = Config::load_from_raw(None, Some(&path)).expect("skills_dir should load");
            assert_eq!(
                config
                    .model
                    .as_ref()
                    .and_then(|m| m.skills_dir.as_deref().map(|p| p.to_str().unwrap())),
                Some(".okeanos/skills")
            );
        }

        #[test]
        fn test_model_capabilities_section_known_model() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[model]
name = "gpt-4o"
"#,
            );
            let config = Config::load_from_raw(None, Some(&path)).expect("known model should load");
            let caps = config.to_model_capabilities(None);
            assert!(caps.tool_calling);
            assert!(caps.structured_output);
            assert_eq!(caps.max_context, 128_000); // bundled catalog value
            assert_eq!(caps.max_output, 16_384);
            // Coding rank 0.29 (bundled): above the Small line, below Frontier.
            assert_eq!(caps.tier, crate::model::ModelTier::Mid);
        }

        #[test]
        fn provider_socks5_proxy_validation_rejects_non_socks_and_malformed_urls() {
            let config = |proxy: &str| -> Config {
                toml::from_str(&format!(
                    "[providers.default]\napi_key = \"test\"\nsocks5_proxy = \"{proxy}\"\n"
                ))
                .unwrap()
            };
            assert!(config("socks5://127.0.0.1:1080").validate().is_ok());
            assert!(config("socks5h://proxy.example:1080").validate().is_ok());
            let error = config("https://proxy.example:1080").validate().unwrap_err();
            assert!(error.to_string().contains("socks5:// or socks5h://"));
            assert!(config("socks5://").validate().is_err());
        }

        #[test]
        fn test_model_section_overrides_survive_catalog_and_validate_wire_api() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[model]
name = "gpt-4o"
max_context = 50000
reasoning = "high"

[models."gpt-4o"]
reasoning_levels = ["high"]
"#,
            );
            let config = Config::load_from_raw(None, Some(&path)).unwrap();
            let caps = config.to_model_capabilities(None);
            assert_eq!(caps.max_context, 50_000);
            assert_eq!(caps.max_output, 16_384);
            config.validate().unwrap();

            let mut bad = config.clone();
            bad.providers = std::collections::HashMap::from([(
                "default".into(),
                ProviderSection {
                    kind: Some("anthropic".into()),
                    wire_api: Some("responses".into()),
                    ..Default::default()
                },
            )]);
            assert!(bad.validate().is_err());
        }

        #[test]
        fn reasoning_levels_follow_model_provider_listing_priority() {
            let base_url = format!(
                "https://reasoning-priority-{}.example/v1",
                std::process::id()
            );
            crate::model::list::write_cached_listing(
                &base_url,
                &[crate::model::list::ListedModel {
                    id: "thinker".into(),
                    reasoning: Some(true),
                    reasoning_levels: Some(vec!["low".into(), "high".into()]),
                    ..Default::default()
                }],
            )
            .unwrap();
            let config = |provider_levels: &str, model_levels: &str| -> Config {
                toml::from_str(&format!(
                    r#"
[model]
name = "vendor/thinker"
[providers.vendor]
kind = "openai-compatible"
base_url = "{base_url}"
api_key = "test"
{provider_levels}
{model_levels}
"#
                ))
                .unwrap()
            };
            assert_eq!(
                config("", "").to_model_capabilities(None).reasoning_levels,
                ["low", "high"]
            );
            assert_eq!(
                config(r#"reasoning_levels = ["xhigh", "max"]"#, "")
                    .to_model_capabilities(None)
                    .reasoning_levels,
                ["xhigh", "max"]
            );
            assert_eq!(
                config(
                    r#"reasoning_levels = ["xhigh", "max"]"#,
                    "[models.\"vendor/thinker\"]\nreasoning_levels = [\"max\"]"
                )
                .to_model_capabilities(None)
                .reasoning_levels,
                ["max"]
            );

            // Nothing describes the model: no levels are guessed, whatever its name.
            let unlisted: Config = toml::from_str(
                r#"
[model]
name = "claude-sonnet-4"
[provider]
kind = "anthropic"
api_key = "test"
"#,
            )
            .unwrap();
            if crate::model::list::cached_entry(
                crate::model::registry::ProviderKind::Anthropic.default_base_url(),
                "claude-sonnet-4",
            )
            .is_none()
            {
                assert!(
                    unlisted
                        .to_model_capabilities(None)
                        .reasoning_levels
                        .is_empty()
                );
            }
            if let Some(path) = crate::model::list::listing_cache_file_path(&base_url) {
                let _ = std::fs::remove_file(path);
            }
        }

        #[test]
        fn reasoning_body_rejects_unknown_placeholders_and_allows_nested_templates() {
            let invalid: Config = toml::from_str(
                r#"
[providers.default]
reasoning_body = { reasoning = { effort = "{effort}" } }
"#,
            )
            .unwrap();
            assert!(
                invalid
                    .validate()
                    .unwrap_err()
                    .to_string()
                    .contains("{effort}")
            );

            let valid: Config = toml::from_str(
                r#"
[providers.default]
reasoning_body = { reasoning = { effort = "{level}" } }
"#,
            )
            .unwrap();
            valid.validate().unwrap();
        }

        #[test]
        fn test_model_capabilities_section_explicit_override() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[model]
name = "my-local-model"
tier = "small"
max_context = 8192
max_output = 2048
[model.capabilities]
tool_calling = false
structured_output = false
thinking = false
temperature_supported = true
tier = "small"
"#,
            );
            let config = Config::load_from_raw(None, Some(&path))
                .expect("explicit capabilities should load");
            let caps = config.to_model_capabilities(None);
            assert!(!caps.tool_calling);
            assert!(!caps.structured_output);
            assert!(!caps.thinking);
            assert_eq!(caps.max_context, 8192);
            assert_eq!(caps.max_output, 2048);
            assert_eq!(caps.tier, crate::model::ModelTier::Small);
        }

        #[test]
        fn test_model_capabilities_section_local_model_requires_explicit() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[model]
name = "my-local-model"
tier = "small"
"#,
            );
            let config = Config::load_from_raw(None, Some(&path)).expect("load_raw should succeed");
            let err = config.validate().unwrap_err();
            assert!(err.to_string().contains("is missing context size"));
        }

        #[test]
        fn test_model_capabilities_section_local_model_partial_explicit_fails() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[model]
name = "my-local-model"
tier = "small"
[model.capabilities]
tool_calling = false
# missing other required fields
"#,
            );
            let config = Config::load_from_raw(None, Some(&path)).expect("load_raw should succeed");
            let err = config.validate().unwrap_err();
            assert!(err.to_string().contains("is missing context size"));
        }

        #[test]
        fn test_model_capabilities_section_tier_override() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[model]
name = "gpt-4o"
[model.capabilities]
tier = "small"
"#,
            );
            let config =
                Config::load_from_raw(None, Some(&path)).expect("tier override should load");
            let caps = config.to_model_capabilities(None);
            // Explicit tier in capabilities should override known model tier
            assert_eq!(caps.tier, crate::model::ModelTier::Small);
        }

        #[test]
        fn test_model_capabilities_invalid_tier_in_capabilities() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[model]
name = "my-local-model"
[model.capabilities]
tool_calling = false
structured_output = false
thinking = false
max_context = 4096
max_output = 2048
temperature_supported = true
tier = "invalid"
"#,
            );
            let config = Config::load_from_raw(None, Some(&path)).expect("load_raw should succeed");
            let err = config.validate().unwrap_err();
            assert!(
                err.to_string()
                    .contains("model.capabilities.tier must be 'small' or 'frontier'")
            );
        }

        #[test]
        fn test_load_raw_then_validate() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[context]
cap = 8192
max_iterations = 50
"#,
            );
            let config = Config::load_from_raw(None, Some(&path)).expect("load_raw should succeed");
            config.validate().expect("validate should succeed");
        }

        #[test]
        fn test_load_raw_without_validate_can_fail() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[context]
cap = 0
"#,
            );
            // load_raw should succeed (no validation)
            let config = Config::load_from_raw(None, Some(&path)).expect("load_raw should succeed");
            // validate should fail
            let err = config.validate().unwrap_err();
            assert!(err.to_string().contains("context.cap must be > 0"));
        }

        #[test]
        fn test_save_model_tier_preserves_secret_placeholders_and_clears_auto() {
            let dir = tmp_dir();
            let path = dir.join("config.toml");
            write_file(
                &path,
                r#"
[provider]
kind = "openai-compatible"
base_url = "https://openrouter.ai/api/v1"
api_key = "{env:OPENROUTER_API_KEY}"

[model]
name = "anthropic/claude-sonnet-4"
"#,
            );

            Config::save_model_tier_at(
                &path,
                "anthropic/claude-sonnet-4",
                Some(ModelTier::Frontier),
            )
            .expect("save explicit tier");
            let saved = std::fs::read_to_string(&path).expect("read saved config");
            assert!(
                saved.contains("{env:OPENROUTER_API_KEY}"),
                "secret placeholder must never be expanded: {saved}"
            );
            assert!(
                saved.contains("tier = \"frontier\""),
                "per-model tier should be persisted: {saved}"
            );
            assert!(
                path.with_extension("toml.bak").exists(),
                "existing config should be backed up before write"
            );

            // Reset to auto (None) removes the tier override while preserving secrets.
            Config::save_model_tier_at(&path, "anthropic/claude-sonnet-4", None)
                .expect("clear tier for auto");
            let cleared = std::fs::read_to_string(&path).expect("read cleared config");
            assert!(cleared.contains("{env:OPENROUTER_API_KEY}"));
            assert!(
                !cleared.contains("tier ="),
                "tier override should be removed when reset to auto: {cleared}"
            );
        }
    }
}
