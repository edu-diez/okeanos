//! List the models a provider offers, for the setup's model picker.
//!
//! Each provider family has its own listing endpoint and response shape. Parsing is
//! kept separate from the HTTP call so it can be tested against fixtures.

use crate::model::registry::ProviderKind;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

/// Give up on a listing after this long; the user can still type a model name.
pub const LIST_TIMEOUT: Duration = Duration::from_secs(15);
pub const STARTUP_LIST_TIMEOUT: Duration = Duration::from_secs(5);
pub const LISTING_CACHE_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
static CACHE_TEMP_ID: AtomicU64 = AtomicU64::new(0);

/// One untrusted provider-list entry. Missing or invalid fields remain unknown.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ListedModel {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    pub context: Option<usize>,
    pub max_output: Option<usize>,
    pub tool_calling: Option<bool>,
    pub vision: Option<bool>,
    pub reasoning: Option<bool>,
    /// Reasoning efforts the provider says this model accepts.
    #[serde(default)]
    pub reasoning_levels: Option<Vec<String>>,
    pub input_per_million: Option<f64>,
    pub output_per_million: Option<f64>,
    pub cache_read_per_million: Option<f64>,
    pub cache_write_per_million: Option<f64>,
}

impl ListedModel {
    pub fn display_name(&self) -> &str {
        self.name
            .as_deref()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or(&self.id)
    }
}

/// Ask the provider at `base_url` for its model ids, sorted and de-duplicated.
///
/// `api_key` may be empty for providers that need none (e.g. local Ollama). The error is a
/// short, user-facing sentence.
pub async fn list_models(
    kind: ProviderKind,
    base_url: &str,
    api_key: &str,
) -> Result<Vec<String>, String> {
    let body = fetch_listing_body(kind, base_url, api_key, None, LIST_TIMEOUT).await?;
    let ids = parse_model_ids(kind, &body);
    if ids.is_empty() {
        return Err("the provider returned no models".to_string());
    }
    Ok(ids)
}

/// Fetch model entries through a provider-specific SOCKS5 proxy when configured,
/// and refresh the per-provider cache. Every caller must pass the provider's proxy.
pub async fn list_model_entries_with_proxy(
    kind: ProviderKind,
    base_url: &str,
    api_key: &str,
    socks5_proxy: Option<&str>,
    fields: Option<&BTreeMap<String, String>>,
) -> Result<Vec<ListedModel>, String> {
    let body = fetch_listing_body(kind, base_url, api_key, socks5_proxy, LIST_TIMEOUT).await?;
    let entries = parse_model_entries(kind, &body, fields);
    if entries.is_empty() {
        return Err("the provider returned no models".to_string());
    }
    write_cached_listing(base_url, &entries).map_err(|_| "could not cache the model list")?;
    Ok(entries)
}

/// Fetch the raw listing body from a provider.
pub async fn fetch_listing_body(
    kind: ProviderKind,
    base_url: &str,
    api_key: &str,
    socks5_proxy: Option<&str>,
    timeout: Duration,
) -> Result<Value, String> {
    let base = base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err("no base URL".to_string());
    }
    let client = crate::model::http::provider_client(socks5_proxy)
        .map_err(|error| format!("could not build provider client: {error}"))?;
    let mut request = match kind {
        ProviderKind::Anthropic => client
            .get(format!("{base}/v1/models"))
            .query(&[("limit", "1000")])
            .header("anthropic-version", "2023-06-01")
            .header("x-api-key", api_key),
        ProviderKind::Google => client
            .get(format!("{base}/v1beta/models"))
            .query(&[("pageSize", "1000"), ("key", api_key)]),
        // OpenAI's own base URL omits `/v1`, the compatible ones include it.
        ProviderKind::OpenAI => client.get(format!("{base}/v1/models")),
        ProviderKind::OpenAICompatible => client.get(format!("{base}/models")),
    };
    if !api_key.is_empty() && matches!(kind, ProviderKind::OpenAI | ProviderKind::OpenAICompatible)
    {
        request = request.bearer_auth(api_key);
    }

    let response = request
        .timeout(timeout)
        .send()
        .await
        .map_err(describe_transport_error)?;
    let status = response.status();
    if !status.is_success() {
        return Err(match status.as_u16() {
            401 | 403 => "the provider rejected the API key".to_string(),
            404 => "this endpoint has no model list".to_string(),
            code => format!("the provider answered HTTP {code}"),
        });
    }
    let body: Value = response
        .json()
        .await
        .map_err(|_| "the model list was not valid JSON".to_string())?;
    Ok(body)
}

fn describe_transport_error(e: reqwest::Error) -> String {
    if e.is_timeout() {
        "the request timed out".to_string()
    } else if e.is_connect() {
        "could not connect (is the base URL right and the server running?)".to_string()
    } else {
        "the request failed".to_string()
    }
}

/// Extract model ids from a listing response, sorted case-insensitively without duplicates.
pub fn parse_model_ids(kind: ProviderKind, body: &Value) -> Vec<String> {
    parse_model_entries(kind, body, None)
        .into_iter()
        .map(|entry| entry.id)
        .collect()
}

/// Parse provider-documented fields plus common OpenAI-compatible aliases.
pub fn parse_model_entries(
    kind: ProviderKind,
    body: &Value,
    fields: Option<&BTreeMap<String, String>>,
) -> Vec<ListedModel> {
    let rows = match kind {
        ProviderKind::Google => body.get("models").and_then(Value::as_array),
        _ => body.get("data").and_then(Value::as_array),
    };
    let Some(rows) = rows else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for row in rows {
        let id = match kind {
            ProviderKind::Google => row
                .get("name")
                .and_then(Value::as_str)
                .map(|name| name.strip_prefix("models/").unwrap_or(name).to_string()),
            _ => row.get("id").and_then(Value::as_str).map(str::to_string),
        };
        let Some(id) = id.filter(|id| !id.trim().is_empty()) else {
            continue;
        };
        if is_non_chat(kind, row) {
            continue;
        }

        let text = |keys: &[&str]| {
            lookup_values(row, fields, keys)
                .into_iter()
                .find_map(Value::as_str)
        };
        let positive_integer = |keys: &[&str]| {
            lookup_values(row, fields, keys)
                .into_iter()
                .find_map(|value| {
                    value
                        .as_u64()
                        .and_then(|n| usize::try_from(n).ok())
                        .filter(|n| *n > 0)
                })
        };
        let boolean = |keys: &[&str]| {
            lookup_values(row, fields, keys)
                .into_iter()
                .find_map(Value::as_bool)
        };
        let price = |keys: &[&str]| {
            lookup_values(row, fields, keys)
                .into_iter()
                .find_map(|value| {
                    let number = value
                        .as_f64()
                        .or_else(|| value.as_str().and_then(|v| v.parse::<f64>().ok()))?;
                    (number.is_finite() && number >= 0.0).then_some(number)
                })
        };

        let context = positive_integer(&[
            "max_input_tokens",
            "context_length",
            "context_window",
            "inputTokenLimit",
        ]);
        let mut max_output = positive_integer(&[
            "max_output_tokens",
            "max_completion_tokens",
            "max_tokens",
            "outputTokenLimit",
        ]);
        if kind == ProviderKind::OpenAICompatible {
            max_output = max_output.or_else(|| {
                row.pointer("/top_provider/max_completion_tokens")
                    .and_then(Value::as_u64)
                    .and_then(|n| usize::try_from(n).ok())
                    .filter(|n| *n > 0)
            });
        }
        if max_output
            .zip(context)
            .is_some_and(|(output, context)| output > context)
        {
            max_output = None;
        }

        let parameters = row.get("supported_parameters").and_then(Value::as_array);
        let has_parameter = |name: &str| {
            parameters.is_some_and(|items| items.iter().any(|v| v.as_str() == Some(name)))
        };
        let tool_calling =
            boolean(&["supports_tools", "supports_function_calling"]).or_else(|| match kind {
                ProviderKind::OpenAICompatible => {
                    parameters.map(|_| has_parameter("tools") || has_parameter("tool_choice"))
                }
                _ => None,
            });
        let vision = boolean(&["supports_vision", "vision"]).or_else(|| {
            let modality = text(&["architecture.modality", "modality"])?;
            Some(modality.to_ascii_lowercase().contains("image"))
        });
        let reasoning = boolean(&[
            "supports_reasoning",
            "reasoning",
            "capabilities.thinking.supported",
            "thinking",
        ])
        .or_else(|| match kind {
            ProviderKind::OpenAICompatible => parameters.map(|_| has_parameter("reasoning")),
            _ => None,
        });
        // OpenRouter: `reasoning.supported_efforts`; Anthropic: `capabilities.effort`.
        let reasoning_levels = lookup_values(
            row,
            fields,
            &["reasoning.supported_efforts", "capabilities.effort"],
        )
        .into_iter()
        .find_map(listed_reasoning_levels);
        let openrouter_price = |key: &str| {
            row.pointer(key)
                .and_then(|value| {
                    value
                        .as_f64()
                        .or_else(|| value.as_str().and_then(|v| v.parse::<f64>().ok()))
                })
                .map(|v| v * 1_000_000.0)
                .filter(|v| v.is_finite() && *v >= 0.0)
        };
        entries.push(ListedModel {
            name: text(if kind == ProviderKind::Google {
                &["display_name", "displayName"]
            } else {
                &["display_name", "displayName", "name"]
            })
            .map(|name| name.chars().filter(|c| !c.is_control()).collect::<String>())
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty()),
            id,
            context,
            max_output,
            tool_calling,
            vision,
            reasoning,
            reasoning_levels,
            input_per_million: price(&["input_cost_per_million_token", "input_per_million"])
                .or_else(|| {
                    (kind == ProviderKind::OpenAICompatible)
                        .then(|| openrouter_price("/pricing/prompt"))
                        .flatten()
                }),
            output_per_million: price(&["output_cost_per_million_token", "output_per_million"])
                .or_else(|| {
                    (kind == ProviderKind::OpenAICompatible)
                        .then(|| openrouter_price("/pricing/completion"))
                        .flatten()
                }),
            cache_read_per_million: price(&[
                "cache_read_per_million_token",
                "cache_read_per_million",
            ])
            .or_else(|| {
                (kind == ProviderKind::OpenAICompatible)
                    .then(|| openrouter_price("/pricing/input_cache_read"))
                    .flatten()
            }),
            cache_write_per_million: price(&[
                "cache_write_per_million_token",
                "cache_write_per_million",
            ])
            .or_else(|| {
                (kind == ProviderKind::OpenAICompatible)
                    .then(|| openrouter_price("/pricing/input_cache_write"))
                    .flatten()
            }),
        });
    }
    entries.sort_by_key(|entry| entry.id.to_lowercase());
    entries.dedup_by(|a, b| a.id.eq_ignore_ascii_case(&b.id));
    entries
}

fn lookup_values<'a>(
    row: &'a Value,
    fields: Option<&BTreeMap<String, String>>,
    keys: &[&str],
) -> Vec<&'a Value> {
    let mut values = Vec::new();
    let Some(first) = keys.first().copied() else {
        return values;
    };
    let target = match first {
        "max_input_tokens" | "context_length" | "context_window" | "inputTokenLimit" => "context",
        "max_output_tokens" | "max_completion_tokens" | "max_tokens" | "outputTokenLimit" => {
            "max_output"
        }
        "supports_tools" | "supports_function_calling" => "tool_calling",
        "supports_vision" | "vision" => "vision",
        "supports_reasoning" | "reasoning" => "thinking",
        "reasoning.supported_efforts" => "reasoning_levels",
        "input_cost_per_million_token" | "input_per_million" => "input_per_million",
        "output_cost_per_million_token" | "output_per_million" => "output_per_million",
        "cache_read_per_million_token" | "cache_read_per_million" => "cache_read_per_million",
        "cache_write_per_million_token" | "cache_write_per_million" => "cache_write_per_million",
        other => other,
    };
    if let Some(value) = fields
        .and_then(|map| {
            map.get(target).or_else(|| match target {
                "context" => map.get("max_context"),
                "thinking" => map.get("reasoning"),
                _ => None,
            })
        })
        .and_then(|path| value_at(row, path))
    {
        values.push(value);
    }
    values.extend(keys.iter().filter_map(|path| value_at(row, path)));
    values
}

/// Accept a list of level names, or an object whose keys are levels marked
/// `{"supported": true}` (ordered from least to most effort). Untrusted values that
/// are not usable level names are dropped; no usable level means unknown.
fn listed_reasoning_levels(value: &Value) -> Option<Vec<String>> {
    let mut levels: Vec<String> = match value {
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        Value::Object(map) => {
            if map.get("supported").and_then(Value::as_bool) == Some(false) {
                return None;
            }
            let mut levels: Vec<String> = map
                .iter()
                .filter(|(_, support)| {
                    support.get("supported").and_then(Value::as_bool) == Some(true)
                })
                .map(|(level, _)| level.clone())
                .collect();
            levels.sort_by_key(|level| {
                crate::model::ReasoningLevel::new(level.as_str())
                    .budget_tokens()
                    .unwrap_or(usize::MAX)
            });
            levels
        }
        _ => return None,
    };
    let mut seen = std::collections::HashSet::new();
    levels.retain(|level| {
        !level.is_empty()
            && level.trim() == level
            && level != "default"
            && !level.chars().any(char::is_control)
            && seen.insert(level.clone())
    });
    (!levels.is_empty()).then_some(levels)
}

fn value_at<'a>(row: &'a Value, path: &str) -> Option<&'a Value> {
    if path.starts_with('/') {
        return row.pointer(path);
    }
    path.split('.').try_fold(row, |value, part| value.get(part))
}

fn is_non_chat(kind: ProviderKind, row: &Value) -> bool {
    if kind == ProviderKind::Google
        && row
            .get("supportedGenerationMethods")
            .and_then(Value::as_array)
            .is_some_and(|methods| {
                !methods
                    .iter()
                    .any(|method| method.as_str() == Some("generateContent"))
            })
    {
        return true;
    }
    let model_type = ["model_type", "type", "object"]
        .iter()
        .find_map(|key| row.get(key).and_then(Value::as_str))
        .unwrap_or_default()
        .to_ascii_lowercase();
    [
        "embedding",
        "rerank",
        "image",
        "audio",
        "moderation",
        "transcription",
        "speech",
    ]
    .iter()
    .any(|kind| model_type.contains(kind))
}

fn normalized_base_url(base_url: &str) -> String {
    let Ok(mut url) = reqwest::Url::parse(base_url.trim()) else {
        return base_url.trim().trim_end_matches('/').to_string();
    };
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    url.to_string().trim_end_matches('/').to_string()
}

fn listing_cache_path(base_url: &str) -> Option<PathBuf> {
    let digest = Sha256::digest(normalized_base_url(base_url).as_bytes());
    let filename = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    Some(
        dirs::cache_dir()?
            .join("okeanos")
            .join("listings")
            .join(format!("{filename}.json")),
    )
}

#[doc(hidden)]
pub fn listing_cache_file_path(base_url: &str) -> Option<PathBuf> {
    listing_cache_path(base_url)
}

pub fn cached_listing(base_url: &str) -> Option<Vec<ListedModel>> {
    let path = listing_cache_path(base_url)?;
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

pub fn cached_entry(base_url: &str, model_id: &str) -> Option<ListedModel> {
    let entries = cached_listing(base_url)?;
    match_cached_entry(&entries, model_id)
}

fn match_cached_entry(entries: &[ListedModel], model_id: &str) -> Option<ListedModel> {
    let matches_suffix = |haystack: &str, needle: &str| {
        haystack.len() > needle.len()
            && haystack.as_bytes()[haystack.len() - needle.len() - 1] == b'/'
            && haystack[haystack.len() - needle.len()..].eq_ignore_ascii_case(needle)
    };

    // 1. Exact match (including :variant suffixes)
    if let Some(entry) = entries.iter().find(|e| e.id.eq_ignore_ascii_case(model_id)) {
        return Some(entry.clone());
    }
    // 2. Provider-prefixed match (e.g. "anthropic/claude-sonnet-4" matching "claude-sonnet-4")
    if let Some(entry) = entries.iter().find(|e| matches_suffix(model_id, &e.id)) {
        return Some(entry.clone());
    }
    // 3. Base model fallback stripping :variant suffixes (OpenRouter :free, :nitro, etc.)
    let base = model_id.split(':').next()?;
    if base != model_id {
        if let Some(entry) = entries.iter().find(|e| e.id.eq_ignore_ascii_case(base)) {
            return Some(entry.clone());
        }
        if let Some(entry) = entries.iter().find(|e| matches_suffix(base, &e.id)) {
            return Some(entry.clone());
        }
    }
    None
}

pub fn listing_cache_is_stale(base_url: &str) -> bool {
    let Some(path) = listing_cache_path(base_url) else {
        return true;
    };
    listing_is_stale(&path, LISTING_CACHE_MAX_AGE)
}

fn listing_is_stale(path: &Path, max_age: Duration) -> bool {
    std::fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
        .is_none_or(|age| age > max_age)
}

pub fn write_cached_listing(base_url: &str, entries: &[ListedModel]) -> std::io::Result<()> {
    let Some(path) = listing_cache_path(base_url) else {
        return Ok(());
    };
    write_listing_cache(&path, entries)
}

/// Load provider caches and refresh stale listings without delaying startup.
/// A missing cache is fetched synchronously only for the selected model when
/// its required capabilities cannot be resolved from other sources.
pub async fn prepare_startup(config: &crate::config::Config, refresh: bool) {
    let offline = std::env::var_os("OKEANOS_OFFLINE").is_some();
    let mut providers: Vec<_> = config.providers.iter().collect();
    providers.sort_by_key(|(name, _)| name.as_str());

    if refresh && !offline {
        for (_, section) in &providers {
            let Some(spec) = crate::model::registry::ProviderSpec::from_section(section) else {
                continue;
            };
            if !listing_cache_is_stale(&spec.base_url) {
                continue;
            }
            // The selected model's missing capabilities are fetched below with a
            // bounded wait; don't launch a second request for the same provider.
            if let Some(name) = config
                .model
                .as_ref()
                .and_then(|model| model.name.as_deref())
                && !config.missing_required_model_capabilities(name).is_empty()
                && cached_listing(&spec.base_url).is_none()
                && crate::model::registry::resolve(config, name)
                    .0
                    .is_some_and(|selected| selected.base_url == spec.base_url)
            {
                continue;
            }
            let fields = section.listing_fields.clone();
            tokio::spawn(async move {
                if let Ok(body) = fetch_listing_body(
                    spec.kind,
                    &spec.base_url,
                    &spec.api_key,
                    spec.socks5_proxy.as_deref(),
                    LIST_TIMEOUT,
                )
                .await
                {
                    let entries = parse_model_entries(spec.kind, &body, fields.as_ref());
                    if !entries.is_empty()
                        && let Err(error) = write_cached_listing(&spec.base_url, &entries)
                    {
                        tracing::debug!("provider listing cache write failed: {error}");
                    }
                }
            });
        }
    }

    if !refresh || offline {
        return;
    }
    let Some(name) = config
        .model
        .as_ref()
        .and_then(|model| model.name.as_deref())
    else {
        return;
    };
    if config.missing_required_model_capabilities(name).is_empty() {
        return;
    }
    let (Some(spec), model_id) = crate::model::registry::resolve(config, name) else {
        return;
    };
    if cached_listing(&spec.base_url).is_some() {
        return;
    }
    let section = name
        .split_once('/')
        .and_then(|(provider, _)| config.providers.get(provider));
    let fields = section.and_then(|section| section.listing_fields.as_ref());
    match fetch_listing_body(
        spec.kind,
        &spec.base_url,
        &spec.api_key,
        spec.socks5_proxy.as_deref(),
        STARTUP_LIST_TIMEOUT,
    )
    .await
    {
        Ok(body) => {
            let entries = parse_model_entries(spec.kind, &body, fields);
            if !entries.is_empty()
                && let Err(error) = write_cached_listing(&spec.base_url, &entries)
            {
                tracing::debug!("provider listing cache write failed: {error}");
            }
            if !entries
                .iter()
                .any(|entry| entry.id.eq_ignore_ascii_case(&model_id))
            {
                tracing::debug!("selected model {model_id} is absent from the provider listing");
            }
        }
        Err(error) => tracing::debug!("provider listing startup fetch failed: {error}"),
    }
}

fn write_listing_cache(path: &Path, entries: &[ListedModel]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let id = CACHE_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let temp = path.with_extension(format!("tmp-{}-{id}", std::process::id()));
    std::fs::write(
        &temp,
        serde_json::to_vec(entries).map_err(std::io::Error::other)?,
    )?;
    if let Err(error) = std::fs::rename(&temp, path) {
        if path.exists() {
            std::fs::remove_file(path)?;
            std::fs::rename(&temp, path)?;
        } else {
            return Err(error);
        }
    }
    Ok(())
}

/// Indices of `ids` matching every whitespace-separated term of `query`
/// (case-insensitive substring), in list order. An empty query matches everything.
pub fn filter_models(ids: &[String], query: &str) -> Vec<usize> {
    let terms: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    ids.iter()
        .enumerate()
        .filter(|(_, id)| {
            let id = id.to_lowercase();
            terms.iter().all(|t| id.contains(t.as_str()))
        })
        .map(|(i, _)| i)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn openai_style_listing_is_sorted_and_deduplicated() {
        let body = json!({"object": "list", "data": [
            {"id": "gpt-4o"}, {"id": "GPT-3.5"}, {"id": "gpt-4o"}, {"id": ""}, {"nope": 1}
        ]});
        assert_eq!(
            parse_model_ids(ProviderKind::OpenAICompatible, &body),
            ["GPT-3.5", "gpt-4o"]
        );
    }

    #[test]
    fn anthropic_listing_reads_data_ids() {
        let body = json!({"data": [{"id": "claude-sonnet-4", "type": "model"}], "has_more": false});
        assert_eq!(
            parse_model_ids(ProviderKind::Anthropic, &body),
            ["claude-sonnet-4"]
        );
    }

    #[test]
    fn provider_display_names_are_kept_separate_from_routing_ids() {
        for (kind, body, id, name) in [
            (
                ProviderKind::OpenAICompatible,
                json!({"data": [{
                    "id": "vendor/example-model-550b:free",
                    "name": "Example Model (free)"
                }]}),
                "vendor/example-model-550b:free",
                "Example Model (free)",
            ),
            (
                ProviderKind::Anthropic,
                json!({"data": [{
                    "id": "claude-custom", "display_name": "Claude Custom"
                }]}),
                "claude-custom",
                "Claude Custom",
            ),
            (
                ProviderKind::Google,
                json!({"models": [{
                    "name": "models/gemini-custom", "displayName": "Gemini Custom"
                }]}),
                "gemini-custom",
                "Gemini Custom",
            ),
            (
                ProviderKind::OpenAI,
                json!({"data": [{
                    "id": "chat-custom", "display_name": "Chat Custom"
                }]}),
                "chat-custom",
                "Chat Custom",
            ),
        ] {
            let entries = parse_model_entries(kind, &body, None);
            assert_eq!(entries[0].id, id);
            assert_eq!(entries[0].display_name(), name);
        }
    }

    #[test]
    fn display_names_use_custom_paths_and_fall_back_when_absent_or_invalid() {
        let fields = BTreeMap::from([("display_name".into(), "metadata.title".into())]);
        let body = json!({"data": [
            {"id": "a", "metadata": {"title": " Custom\n Name\u{1b} "}, "name": "Ignored"},
            {"id": "b", "name": 42},
            {"id": "c", "name": " \n "},
            {"id": "d"}
        ]});
        let entries = parse_model_entries(ProviderKind::OpenAICompatible, &body, Some(&fields));
        assert_eq!(entries[0].display_name(), "Custom Name");
        for entry in &entries[1..] {
            assert_eq!(entry.display_name(), entry.id);
        }
        let google = parse_model_entries(
            ProviderKind::Google,
            &json!({"models": [{"name": "models/gemini"}]}),
            None,
        );
        assert_eq!(google[0].display_name(), "gemini");
        let old: ListedModel = serde_json::from_value(json!({
            "id": "old", "context": null, "max_output": null, "tool_calling": null,
            "vision": null, "reasoning": null, "input_per_million": null,
            "output_per_million": null, "cache_read_per_million": null,
            "cache_write_per_million": null
        }))
        .unwrap();
        assert_eq!(old.display_name(), "old");

        let config = crate::config::Config {
            providers: std::collections::HashMap::from([(
                "default".into(),
                crate::config::ProviderSection {
                    listing_fields: Some(fields),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        };
        config.validate().unwrap();
    }

    #[tokio::test]
    async fn startup_fetches_uncached_names_without_duplicate_capability_requests() {
        use crate::config::{Config, ModelSection, ProviderSection};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for id in ["gpt-4o", "new-display-model"] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!(
                "http://{}/{}",
                listener.local_addr().unwrap(),
                uuid::Uuid::new_v4()
            );
            let body = json!({"data": [{
                "id": id, "name": "Friendly Model", "context_length": 64000,
                "supports_tools": true
            }]})
            .to_string();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0u8; 4096];
                assert!(stream.read(&mut request).await.unwrap() > 0);
                stream.write_all(format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                ).as_bytes()).await.unwrap();
                drop(stream);
                assert!(
                    tokio::time::timeout(Duration::from_millis(100), listener.accept())
                        .await
                        .is_err(),
                    "startup must not duplicate the selected provider's listing request"
                );
            });
            let config = Config {
                model: Some(ModelSection {
                    name: Some(id.into()),
                    ..Default::default()
                }),
                providers: std::collections::HashMap::from([(
                    "default".into(),
                    ProviderSection {
                        kind: Some("openai-compatible".into()),
                        base_url: Some(url.clone()),
                        api_key: Some("test-key".into()),
                        ..Default::default()
                    },
                )]),
                ..Default::default()
            };
            prepare_startup(&config, true).await;
            tokio::time::timeout(Duration::from_secs(5), server)
                .await
                .unwrap()
                .unwrap();
            let entries = cached_listing(&url).expect("startup cached the provider listing");
            assert_eq!(entries[0].display_name(), "Friendly Model");
            std::fs::remove_file(listing_cache_path(&url).unwrap()).unwrap();
        }
    }

    #[test]
    fn anthropic_and_google_listings_keep_documented_metadata() {
        let anthropic = json!({"data": [{
            "id": "claude-custom",
            "type": "model",
            "max_input_tokens": 200000,
            "max_tokens": 8192,
            "supports_tools": true
        }]});
        let anthropic = parse_model_entries(ProviderKind::Anthropic, &anthropic, None);
        assert_eq!(anthropic[0].context, Some(200_000));
        assert_eq!(anthropic[0].max_output, Some(8192));
        assert_eq!(anthropic[0].tool_calling, Some(true));

        let google = json!({"models": [{
            "name": "models/gemini-custom",
            "inputTokenLimit": 1000000,
            "outputTokenLimit": 8192,
            "supports_function_calling": true,
            "supports_vision": true,
            "supportedGenerationMethods": ["generateContent"]
        }]});
        let google = parse_model_entries(ProviderKind::Google, &google, None);
        assert_eq!(google[0].id, "gemini-custom");
        assert_eq!(google[0].context, Some(1_000_000));
        assert_eq!(google[0].max_output, Some(8192));
        assert_eq!(google[0].tool_calling, Some(true));
        assert_eq!(google[0].vision, Some(true));
    }

    #[test]
    fn google_listing_keeps_generative_models_and_strips_prefix() {
        let body = json!({"models": [
            {"name": "models/gemini-1.5-pro", "supportedGenerationMethods": ["generateContent", "countTokens"]},
            {"name": "models/text-embedding-004", "supportedGenerationMethods": ["embedContent"]},
            {"name": "models/gemini-flash"}
        ]});
        assert_eq!(
            parse_model_ids(ProviderKind::Google, &body),
            ["gemini-1.5-pro", "gemini-flash"]
        );
    }

    #[test]
    fn openai_compatible_listing_preserves_capabilities_and_openrouter_prices() {
        let body = json!({"data": [{
            "id": "vendor/chat-model",
            "object": "model",
            "context_length": 131072,
            "top_provider": {"max_completion_tokens": 8192},
            "architecture": {"modality": "text->text,image"},
            "supported_parameters": ["tools", "reasoning"],
            "pricing": {"prompt": "0.000002", "completion": "0.000008"}
        }]});
        let entries = parse_model_entries(ProviderKind::OpenAICompatible, &body, None);
        assert_eq!(entries.len(), 1);
        let model = &entries[0];
        assert_eq!(model.context, Some(131_072));
        assert_eq!(model.max_output, Some(8192));
        assert_eq!(model.tool_calling, Some(true));
        assert_eq!(model.vision, Some(true));
        assert_eq!(model.reasoning, Some(true));
        assert_eq!(model.input_per_million, Some(2.0));
        assert_eq!(model.output_per_million, Some(8.0));
    }

    #[test]
    fn reasoning_levels_come_from_the_provider_listing() {
        let openrouter = json!({"data": [
            {"id": "a/effort", "supported_parameters": ["reasoning"],
             "reasoning": {"supported_efforts": ["high", "medium", "low", "high", " ", "default"]}},
            {"id": "a/any-effort", "supported_parameters": ["reasoning"],
             "reasoning": {"supported_efforts": null}},
            {"id": "a/plain", "supported_parameters": ["tools"]}
        ]});
        let entries = parse_model_entries(ProviderKind::OpenAICompatible, &openrouter, None);
        assert_eq!(
            entries[0].reasoning_levels.as_deref(),
            None,
            "null means the gateway set, not a per-model list"
        );
        assert_eq!(
            entries[1].reasoning_levels,
            Some(vec!["high".into(), "medium".into(), "low".into()])
        );
        assert_eq!(entries[1].reasoning, Some(true));
        assert_eq!(entries[2].reasoning_levels, None);

        let anthropic = json!({"data": [
            {"id": "claude-new", "type": "model", "capabilities": {
                "thinking": {"supported": true},
                "effort": {"supported": true, "xhigh": {"supported": true},
                    "high": {"supported": true}, "low": {"supported": true},
                    "max": {"supported": false}, "medium": {"supported": true}}}},
            {"id": "claude-old", "type": "model", "capabilities": {
                "thinking": {"supported": false},
                "effort": {"supported": false, "low": {"supported": true}}}}
        ]});
        let entries = parse_model_entries(ProviderKind::Anthropic, &anthropic, None);
        assert_eq!(
            entries[0].reasoning_levels,
            Some(vec![
                "low".into(),
                "medium".into(),
                "high".into(),
                "xhigh".into()
            ])
        );
        assert_eq!(entries[0].reasoning, Some(true));
        assert_eq!(entries[1].reasoning_levels, None);
        assert_eq!(entries[1].reasoning, Some(false));

        let gateway = json!({"data": [{"id": "g", "meta": {"efforts": ["fast", "deep"]}}]});
        let fields = BTreeMap::from([("reasoning_levels".into(), "meta.efforts".into())]);
        let entries = parse_model_entries(ProviderKind::OpenAICompatible, &gateway, Some(&fields));
        assert_eq!(
            entries[0].reasoning_levels,
            Some(vec!["fast".into(), "deep".into()])
        );
    }

    #[test]
    fn generic_listing_aliases_field_paths_and_non_chat_filtering() {
        let body = json!({"data": [
            {
                "id": "gateway-chat",
                "limits": {"prompt": 64000, "completion": 4096},
                "features": {"functions": true, "images": false},
                "cost": {"input": 0.25, "output": 1.5}
            },
            {"id": "gateway-embed", "model_type": "text-embedding"}
        ]});
        let fields = BTreeMap::from([
            ("context".into(), "limits.prompt".into()),
            ("max_output".into(), "limits.completion".into()),
            ("tool_calling".into(), "features.functions".into()),
            ("vision".into(), "features.images".into()),
            ("input_per_million".into(), "cost.input".into()),
            ("output_per_million".into(), "cost.output".into()),
        ]);
        let entries = parse_model_entries(ProviderKind::OpenAICompatible, &body, Some(&fields));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].context, Some(64_000));
        assert_eq!(entries[0].max_output, Some(4096));
        assert_eq!(entries[0].tool_calling, Some(true));
        assert_eq!(entries[0].vision, Some(false));
        assert_eq!(entries[0].input_per_million, Some(0.25));
        assert_eq!(entries[0].output_per_million, Some(1.5));
    }

    #[test]
    fn invalid_listing_values_and_output_larger_than_context_remain_unknown() {
        let body = json!({"data": [{
            "id": "unsafe-metadata",
            "max_input_tokens": 0,
            "max_output_tokens": 50000,
            "context_window": 32000,
            "supports_tools": "yes",
            "supports_vision": false,
            "input_cost_per_million_token": -1,
            "output_cost_per_million_token": "NaN"
        }]});
        let entries = parse_model_entries(ProviderKind::OpenAICompatible, &body, None);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].context, Some(32_000));
        assert_eq!(entries[0].max_output, None);
        assert_eq!(entries[0].tool_calling, None);
        assert_eq!(entries[0].vision, Some(false));
        assert_eq!(entries[0].input_per_million, None);
        assert_eq!(entries[0].output_per_million, None);
    }

    #[test]
    fn listing_cache_roundtrips_expires_and_does_not_key_by_credentials() {
        let url = format!("https://cache-test-{}.example/v1/", std::process::id());
        let credential_url = format!(
            "https://user:secret@cache-test-{}.example/v1/?key=secret",
            std::process::id()
        );
        let path = listing_cache_path(&url).unwrap();
        assert_eq!(path, listing_cache_path(&credential_url).unwrap());
        assert!(listing_is_stale(&path, LISTING_CACHE_MAX_AGE));
        let entry = ListedModel {
            id: "local-model".into(),
            context: Some(64_000),
            tool_calling: Some(true),
            ..Default::default()
        };
        write_listing_cache(&path, std::slice::from_ref(&entry)).unwrap();
        assert_eq!(cached_listing(&url).unwrap(), [entry]);
        assert!(!listing_is_stale(&path, LISTING_CACHE_MAX_AGE));
        assert!(listing_is_stale(&path, Duration::ZERO));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn cached_listing_layers_before_explicit_model_capabilities() {
        let base_url = format!("https://capability-test-{}.example/v1", std::process::id());
        let path = listing_cache_path(&base_url).unwrap();
        let entry = ListedModel {
            id: "gateway-model".into(),
            context: Some(128_000),
            max_output: Some(16_000),
            tool_calling: Some(true),
            vision: Some(true),
            reasoning: Some(true),
            output_per_million: Some(2.0),
            ..Default::default()
        };
        write_cached_listing(&base_url, std::slice::from_ref(&entry)).unwrap();
        let base = crate::config::Config {
            model: Some(crate::config::ModelSection {
                name: Some("default/gateway-model".into()),
                ..Default::default()
            }),
            providers: std::collections::HashMap::from([(
                "default".into(),
                crate::config::ProviderSection {
                    kind: Some("openai-compatible".into()),
                    base_url: Some(base_url),
                    api_key: Some("test-key".into()),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        };
        let capabilities = base.to_model_capabilities(None);
        assert_eq!(capabilities.max_context, 128_000);
        assert_eq!(capabilities.max_output, 16_000);
        assert!(capabilities.tool_calling && capabilities.vision && capabilities.thinking);
        assert_eq!(capabilities.tier, crate::model::ModelTier::Frontier);

        let mut explicit = base.clone();
        explicit.model.as_mut().unwrap().capabilities =
            Some(crate::config::ModelCapabilitiesSection {
                max_context: Some(64_000),
                tool_calling: Some(false),
                ..Default::default()
            });
        let capabilities = explicit.to_model_capabilities(None);
        assert_eq!(capabilities.max_context, 64_000);
        assert!(!capabilities.tool_calling);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn unexpected_shapes_give_no_models() {
        assert!(parse_model_ids(ProviderKind::OpenAI, &json!({"error": "x"})).is_empty());
        assert!(parse_model_ids(ProviderKind::Google, &json!([])).is_empty());
    }

    #[test]
    fn filter_requires_every_term_case_insensitively() {
        let ids: Vec<String> = ["openai/gpt-4o", "openai/gpt-4o-mini", "anthropic/claude-3"]
            .map(String::from)
            .to_vec();
        assert_eq!(filter_models(&ids, ""), [0, 1, 2]);
        assert_eq!(filter_models(&ids, "GPT mini"), [1]);
        assert_eq!(filter_models(&ids, "claude  3"), [2]);
        assert!(filter_models(&ids, "llama").is_empty());
    }

    /// Serve one canned response on localhost and return (base URL, the request received).
    async fn serve_once(status: &str, body: &str) -> (String, tokio::task::JoinHandle<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let handle = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let n = socket.read(&mut buf).await.unwrap();
            socket.write_all(response.as_bytes()).await.unwrap();
            String::from_utf8_lossy(&buf[..n]).to_string()
        });
        (base, handle)
    }

    #[tokio::test]
    async fn lists_models_with_bearer_auth_from_the_models_endpoint() {
        let (base, server) = serve_once("200 OK", r#"{"data":[{"id":"b"},{"id":"a"}]}"#).await;
        let ids = list_models(
            ProviderKind::OpenAICompatible,
            &format!("{base}/v1/"),
            "sk-test",
        )
        .await
        .unwrap();
        assert_eq!(ids, ["a", "b"]);
        let request = server.await.unwrap().to_lowercase();
        assert!(request.starts_with("get /v1/models "), "{request}");
        assert!(
            request.contains("authorization: bearer sk-test"),
            "{request}"
        );
    }

    #[tokio::test]
    async fn startup_fetches_and_caches_missing_capabilities_from_local_provider() {
        let body = r#"{"data":[{"id":"startup-model","max_input_tokens":64000,"max_output_tokens":8192,"supports_tools":true}]}"#;
        let (base, server) = serve_once("200 OK", body).await;
        let path = listing_cache_path(&base).unwrap();
        let config = crate::config::Config {
            model: Some(crate::config::ModelSection {
                name: Some("default/startup-model".into()),
                ..Default::default()
            }),
            providers: std::collections::HashMap::from([(
                "default".into(),
                crate::config::ProviderSection {
                    kind: Some("openai-compatible".into()),
                    base_url: Some(base.clone()),
                    api_key: Some("test-key".into()),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        };
        prepare_startup(&config, true).await;
        server.await.unwrap();
        // Wait for the async fetch task to write the cache.
        for _ in 0..500 {
            if cached_listing(&base).is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(config.validate().is_ok());
        let entry = cached_entry(&base, "startup-model").unwrap();
        assert_eq!(entry.context, Some(64_000));
        assert_eq!(entry.tool_calling, Some(true));
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn keyless_local_server_gets_no_auth_header() {
        let (base, server) = serve_once("200 OK", r#"{"data":[{"id":"llama3"}]}"#).await;
        list_models(ProviderKind::OpenAICompatible, &base, "")
            .await
            .unwrap();
        assert!(
            !server
                .await
                .unwrap()
                .to_lowercase()
                .contains("authorization")
        );
    }

    #[tokio::test]
    async fn anthropic_uses_its_own_headers_and_path() {
        let (base, server) = serve_once("200 OK", r#"{"data":[{"id":"claude-x"}]}"#).await;
        list_models(ProviderKind::Anthropic, &base, "k")
            .await
            .unwrap();
        let request = server.await.unwrap().to_lowercase();
        assert!(
            request.starts_with("get /v1/models?limit=1000 "),
            "{request}"
        );
        assert!(request.contains("x-api-key: k"), "{request}");
        assert!(
            request.contains("anthropic-version: 2023-06-01"),
            "{request}"
        );
    }

    #[tokio::test]
    async fn http_failures_become_readable_errors() {
        let (base, _s) = serve_once("401 Unauthorized", "{}").await;
        let err = list_models(ProviderKind::OpenAI, &base, "bad")
            .await
            .unwrap_err();
        assert!(err.contains("rejected the API key"), "{err}");

        let (base, _s) = serve_once("200 OK", r#"{"data":[]}"#).await;
        let err = list_models(ProviderKind::OpenAI, &base, "k")
            .await
            .unwrap_err();
        assert!(err.contains("no models"), "{err}");

        // Nothing is listening on a freshly released port.
        let port = {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            l.local_addr().unwrap().port()
        };
        let err = list_models(
            ProviderKind::OpenAICompatible,
            &format!("http://127.0.0.1:{port}"),
            "",
        )
        .await
        .unwrap_err();
        assert!(err.contains("could not connect"), "{err}");
    }

    #[test]
    fn match_cached_entry_prioritizes_exact_and_handles_prefix_plus_variant() {
        let entry = |id: &str, context: usize| ListedModel {
            id: id.to_string(),
            context: Some(context),
            ..Default::default()
        };
        let entries = vec![
            entry("nvidia/nemotron", 256_000),
            entry("nvidia/nemotron:free", 1_000_000),
            entry("claude-sonnet-4", 200_000),
        ];

        // 1. Exact match beats base fallback
        assert_eq!(
            match_cached_entry(&entries, "nvidia/nemotron:free")
                .unwrap()
                .context,
            Some(1_000_000)
        );
        // 2. Case-insensitive provider-prefixed match
        assert_eq!(
            match_cached_entry(&entries, "Anthropic/Claude-Sonnet-4")
                .unwrap()
                .id,
            "claude-sonnet-4"
        );
        // 3. Provider-prefixed + :variant fallback
        assert_eq!(
            match_cached_entry(&entries, "anthropic/claude-sonnet-4:free")
                .unwrap()
                .id,
            "claude-sonnet-4"
        );
    }
}
