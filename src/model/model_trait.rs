use crate::context::compaction::{NativeCompactionRequest, NativeCompactionResponse};
use crate::events::ToolCall;
use crate::tool::builtin::EditFormat;
use crate::tool::tool_trait::ToolSpec;
use futures::Stream;
use serde::{Deserialize, Serialize};
use std::pin::Pin;
use std::sync::Arc;
use thiserror::Error;

/// Capabilities declared per model.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct ModelCapabilities {
    /// Model supports native JSON function calling
    pub tool_calling: bool,
    /// Model supports structured output (e.g., JSON schema constrained generation)
    pub structured_output: bool,
    /// Model supports a separate thinking/reasoning channel
    pub thinking: bool,
    /// Reasoning levels accepted by this model, in provider-declared order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasoning_levels: Vec<String>,
    /// Maximum context window in tokens
    pub max_context: usize,
    /// Maximum output tokens per completion
    pub max_output: usize,
    /// Model supports temperature parameter
    pub temperature_supported: bool,
    /// Model accepts image inputs (fail closed: false unless declared).
    #[serde(default)]
    pub vision: bool,
    /// Model tier for tiered prompts and tool selection
    pub tier: ModelTier,
    /// Preferred edit format for this model
    pub edit_format: EditFormat,
}

/// Model capability tier, determines prompt template, tool subset, and generation params.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ModelTier {
    /// Fast/small models: <10B params, 4k–32k context, limited/no native FC.
    /// Examples: Llama 8B, Gemma 2B/9B, Phi-4, Qwen 7B/14B, Haiku.
    #[default]
    Small,
    /// Balanced/mid-tier models: 10B–70B params, 32k–128k context, native FC.
    /// Examples: Llama 3 70B, Mistral Large, Command R+, Sonnet.
    Mid,
    /// Frontier models: >70B params, 128k+ context, full capabilities.
    /// Examples: GPT-4o, GPT-5, Claude Opus, Gemini Ultra.
    Frontier,
}

impl ModelTier {
    /// Tier that sizes resources (tool set, output tokens, tool-result cap, memory) for a
    /// model of this tier with a `max_context` window. The tier describes how capable the
    /// model is; the window decides how much it can hold. A weak model with a roomy window
    /// gets Mid resources (prompt style and simpler schemas still follow the real tier);
    /// Small resources are only for windows under 32k or unknown windows.
    pub fn resource_tier(self, max_context: usize) -> ModelTier {
        if self == ModelTier::Small && max_context >= ROOMY_CONTEXT {
            ModelTier::Mid
        } else {
            self
        }
    }

    /// Ordering used for downgrades: small < mid < frontier.
    pub fn rank(self) -> u8 {
        match self {
            ModelTier::Small => 0,
            ModelTier::Mid => 1,
            ModelTier::Frontier => 2,
        }
    }

    /// The next tier down, if any.
    pub fn lower(self) -> Option<ModelTier> {
        match self {
            ModelTier::Frontier => Some(ModelTier::Mid),
            ModelTier::Mid => Some(ModelTier::Small),
            ModelTier::Small => None,
        }
    }
}

impl ModelCapabilities {
    /// [`ModelTier::resource_tier`] for this model's tier and context window.
    pub fn resource_tier(&self) -> ModelTier {
        self.tier.resource_tier(self.max_context)
    }

    /// Default generation parameters: sampling follows the tier, the output budget
    /// follows [`Self::output_budget`].
    pub fn default_generation_params(&self) -> GenerationParams {
        let mut params = default_generation_params(self.tier);
        params.max_tokens = self.output_budget();
        params
    }

    /// Output-token budget for a request. Frontier-resource models use their declared
    /// `max_output`, bounded to half the context window so input keeps room (cut-off
    /// recovery raises the budget per request when the free context allows). Other resource
    /// tiers use their tier default, never above a declared `max_output`.
    pub fn output_budget(&self) -> Option<usize> {
        let resource = self.resource_tier();
        if self.max_output == 0 {
            return default_generation_params(resource).max_tokens;
        }
        if resource == ModelTier::Frontier {
            let by_window = match self.max_context {
                0 => self.max_output,
                window => window / 2,
            };
            return Some(self.max_output.min(by_window));
        }
        default_generation_params(resource)
            .max_tokens
            .map(|t| t.min(self.max_output))
    }

    /// Lower the declared tier to `tier` (never raises). The edit format follows
    /// the tier only if it was still the old tier's default.
    pub fn lower_tier(&mut self, tier: ModelTier) {
        if tier.rank() >= self.tier.rank() {
            return;
        }
        if self.edit_format == EditFormat::default_for_tier(self.tier) {
            self.edit_format = EditFormat::default_for_tier(tier);
        }
        self.tier = tier;
    }
}

impl std::fmt::Display for ModelTier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ModelTier::Small => write!(f, "small"),
            ModelTier::Mid => write!(f, "mid"),
            ModelTier::Frontier => write!(f, "frontier"),
        }
    }
}

impl std::str::FromStr for ModelTier {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "small" | "fast" => Ok(ModelTier::Small),
            "mid" | "balanced" => Ok(ModelTier::Mid),
            "frontier" => Ok(ModelTier::Frontier),
            _ => Err(format!("invalid tier: {}", s)),
        }
    }
}

/// Generation parameters for a model request.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct GenerationParams {
    pub temperature: Option<f64>,
    pub max_tokens: Option<usize>,
    pub stop_sequences: Option<Vec<String>>,
    pub top_p: Option<f64>,
    /// Provider-neutral reasoning effort; adapters map it to their native knob.
    #[serde(default)]
    pub reasoning: Option<ReasoningLevel>,
    /// Tool selection constraint (default: provider "auto").
    #[serde(default)]
    pub tool_choice: Option<ToolChoice>,
}

/// Provider-neutral reasoning effort.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct ReasoningLevel(String);

impl ReasoningLevel {
    pub fn new(level: impl Into<String>) -> Self {
        Self(level.into())
    }

    /// OpenAI-style reasoning effort, passed through unchanged unless explicitly off.
    pub fn effort(&self) -> Option<&str> {
        (self.0 != "off").then_some(&self.0)
    }

    /// Token budget for providers whose native reasoning control is a token count.
    pub fn budget_tokens(&self) -> Option<usize> {
        match self.0.as_str() {
            "low" => Some(2_048),
            "medium" => Some(8_192),
            "high" => Some(24_576),
            "xhigh" => Some(32_768),
            "max" => Some(65_536),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::str::FromStr for ReasoningLevel {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let value = s.trim();
        if value.is_empty() || value == "default" {
            return Err("reasoning level must not be empty or 'default'".to_string());
        }
        Ok(Self(value.to_string()))
    }
}

impl std::fmt::Display for ReasoningLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Constraint on which tool the model may call.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ToolChoice {
    Auto,
    Required,
    None,
    Tool(String),
}

/// A provider reasoning block that must round-trip verbatim (signatures,
/// encrypted content). Only replayed to the provider that produced it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ReasoningBlock {
    /// Producing provider kind: "anthropic", "openai", "google", ...
    pub provider: String,
    /// Readable text/summary (may be empty).
    #[serde(default)]
    pub text: String,
    /// Anthropic signature, Gemini thoughtSignature, or OpenAI encrypted content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// Anthropic `redacted_thinking`: `signature` then holds the opaque data.
    #[serde(default, skip_serializing_if = "is_false")]
    pub redacted: bool,
    /// Provider item id (OpenAI Responses reasoning item).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

/// Base64-encoded image attached to a message.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ImagePart {
    pub media_type: String,
    pub data: String,
}

impl ImagePart {
    /// `data:` URL form used by OpenAI-style APIs.
    pub fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.media_type, self.data)
    }
}

/// Rich message parts beyond plain text, kept out of the common literal shape.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct MessageExtras {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasoning: Vec<ReasoningBlock>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImagePart>,
    /// Tool result reported a failure.
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_error: bool,
    /// User message the user sent to a turn that was already running (steering, M45).
    #[serde(default, skip_serializing_if = "is_false")]
    pub steered: bool,
}

impl MessageExtras {
    pub fn is_empty(&self) -> bool {
        self.reasoning.is_empty() && self.images.is_empty() && !self.is_error && !self.steered
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// A single message in the conversation for the model.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ModelMessage {
    pub role: ModelRole,
    pub content: String,
    pub tool_calls: Option<Vec<ToolCall>>,
    pub tool_call_id: Option<String>,
    /// Optional thinking/reasoning content (replayed for frontier models).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    #[serde(default, skip_serializing_if = "MessageExtras::is_empty")]
    pub extras: MessageExtras,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ModelRole {
    System,
    #[default]
    User,
    Assistant,
    Tool,
}

/// Response from a model completion request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ModelResponse {
    pub content: String,
    pub tool_calls: Option<Vec<ToolCall>>,
    pub thinking: Option<String>,
    pub usage: Option<Usage>,
    /// Provider reasoning blocks to round-trip on the next request.
    #[serde(default)]
    pub reasoning: Vec<ReasoningBlock>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Usage {
    /// Total prompt tokens, including cached ones.
    pub prompt_tokens: usize,
    pub completion_tokens: usize,
    pub total_tokens: usize,
    /// Prompt tokens served from the provider cache (subset of `prompt_tokens`).
    #[serde(default)]
    pub cache_read_tokens: usize,
    /// Prompt tokens written to the provider cache (subset of `prompt_tokens`).
    #[serde(default)]
    pub cache_write_tokens: usize,
    /// Reasoning tokens (subset of `completion_tokens`).
    #[serde(default)]
    pub reasoning_tokens: usize,
}

/// Streaming chunk from a model.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ModelStreamChunk {
    pub delta: String,
    pub tool_calls: Option<Vec<ToolCall>>,
    pub thinking: Option<String>,
    /// Completed provider reasoning blocks (normally on the final chunk).
    #[serde(default)]
    pub reasoning: Vec<ReasoningBlock>,
    pub finished: bool,
    /// Provider-reported token usage (normally on the final chunk).
    #[serde(default)]
    pub usage: Option<Usage>,
    /// The provider stopped because it hit the output token limit.
    #[serde(default)]
    pub truncated: bool,
}

/// Longest unterminated SSE line a provider stream buffers before failing.
pub const MAX_SSE_LINE_BYTES: usize = 16 * 1024 * 1024;

/// Most bytes one provider response stream may deliver before failing, whatever
/// the requested token limit (a provider that ignores it cannot grow memory forever).
pub const MAX_SSE_RESPONSE_BYTES: usize = 256 * 1024 * 1024;

/// Account for `incoming` new bytes and fail when the partial SSE line in `buffer`
/// (no newline yet) exceeds [`MAX_SSE_LINE_BYTES`] or the response total exceeds
/// [`MAX_SSE_RESPONSE_BYTES`]. The error is not retryable, and pending tool calls
/// are never flushed after it.
pub(crate) fn check_sse_bytes(
    buffer: &[u8],
    received: &mut usize,
    incoming: usize,
) -> Result<(), ModelError> {
    if buffer.len() > MAX_SSE_LINE_BYTES {
        return Err(ModelError::Streaming(format!(
            "provider sent an SSE line longer than {MAX_SSE_LINE_BYTES} bytes; aborting the response"
        )));
    }
    *received = received.saturating_add(incoming);
    if *received > MAX_SSE_RESPONSE_BYTES {
        return Err(ModelError::Streaming(format!(
            "provider response exceeded {MAX_SSE_RESPONSE_BYTES} bytes; aborting the response"
        )));
    }
    Ok(())
}

/// Errors from model providers.
#[derive(Debug, Clone, Error)]
pub enum ModelError {
    #[error("provider error: {0}")]
    Provider(String),
    #[error("rate limited: retry after {retry_after_sec}s")]
    RateLimited { retry_after_sec: u64 },
    #[error("context length exceeded: {0}")]
    ContextLengthExceeded(String),
    #[error(
        "authentication failed: the provider rejected the API key; verify the key and base URL in your provider configuration (a public model list does not validate credentials)"
    )]
    AuthFailed,
    #[error("model not found: {0}")]
    ModelNotFound(String),
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    #[error("streaming error: {0}")]
    Streaming(String),
    #[error("service unavailable: retry after {retry_after_sec}s")]
    ServiceUnavailable { retry_after_sec: u64 },
    #[error("capability missing: {0}")]
    MissingCapability(String),
    /// The connection dropped or errored while the response was streaming.
    #[error("stream interrupted: {0}")]
    StreamInterrupted(String),
}

impl ModelError {
    /// Returns `true` if this error is transient and the call should be
    /// retried with backoff (e.g. rate limiting, temporary service issues).
    ///
    /// Permanent errors (auth failures, invalid requests, missing
    /// capabilities, model not found, context length) must not be retried.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            ModelError::RateLimited { .. }
                | ModelError::ServiceUnavailable { .. }
                | ModelError::StreamInterrupted(_)
        )
    }

    /// Attach a provider `Retry-After` hint (seconds). `0` means "no hint".
    pub fn with_retry_after(self, secs: u64) -> Self {
        match self {
            ModelError::RateLimited { .. } => ModelError::RateLimited {
                retry_after_sec: secs,
            },
            ModelError::ServiceUnavailable { .. } => ModelError::ServiceUnavailable {
                retry_after_sec: secs,
            },
            other => other,
        }
    }
}

/// Extract a retry delay in whole seconds from provider response headers.
///
/// Honors `retry-after-ms` and `retry-after` (delta-seconds form). Returns 0
/// when no usable hint is present.
pub fn retry_after_secs(headers: &reqwest::header::HeaderMap) -> u64 {
    let get = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    if let Some(ms) = get("retry-after-ms").and_then(|v| v.trim().parse::<f64>().ok())
        && ms > 0.0
    {
        return (ms / 1000.0).ceil() as u64;
    }
    get("retry-after")
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|s| *s > 0.0)
        .map(|s| s.ceil() as u64)
        .unwrap_or(0)
}

/// Whether an HTTP error message indicates the prompt exceeded the context window.
pub fn is_context_overflow_message(message: &str) -> bool {
    let m = message.to_lowercase();
    m.contains("context length")
        || m.contains("context_length")
        || m.contains("context window")
        || m.contains("prompt is too long")
        || m.contains("maximum context")
        || m.contains("too many tokens")
        || m.contains("exceeds the maximum number of tokens")
        || m.contains("request too large")
}

/// The Model trait - text-in/text-out as the primitive.
/// Native JSON tool calling is an optional capability (supports_tool_calling), not a requirement.
#[async_trait::async_trait]
pub trait Model: Send + Sync {
    /// Returns the model's declared capabilities.
    fn capabilities(&self) -> &ModelCapabilities;

    /// Returns the model identifier (e.g., "gpt-4o", "llama-3.1-8b").
    fn model_id(&self) -> &str;

    /// Non-streaming completion.
    async fn complete(
        &self,
        messages: &[ModelMessage],
        params: &GenerationParams,
        tools: Option<&[ToolSpec]>,
    ) -> Result<ModelResponse, ModelError>;

    /// Streaming completion.
    async fn stream(
        &self,
        messages: &[ModelMessage],
        params: &GenerationParams,
        tools: Option<&[ToolSpec]>,
    ) -> Result<
        Pin<Box<dyn Stream<Item = Result<ModelStreamChunk, ModelError>> + Send + 'static>>,
        ModelError,
    >;

    /// Optional: provider-native context compaction.
    ///
    /// Returns `None` if not supported (client-side fallback will be used).
    /// Implementations should delegate to provider compaction endpoints
    /// (e.g., OpenAI Responses `compaction_trigger`, Anthropic compaction API).
    async fn compact_native(
        &self,
        _request: NativeCompactionRequest,
    ) -> Result<Option<NativeCompactionResponse>, ModelError> {
        Ok(None)
    }

    /// Validate that the model has the required capabilities.
    fn require_capability(&self, capability: &str) -> Result<(), ModelError> {
        match capability {
            "tool_calling" if !self.capabilities().tool_calling => {
                Err(ModelError::MissingCapability("tool_calling".into()))
            }
            "structured_output" if !self.capabilities().structured_output => {
                Err(ModelError::MissingCapability("structured_output".into()))
            }
            "thinking" if !self.capabilities().thinking => {
                Err(ModelError::MissingCapability("thinking".into()))
            }
            _ => Ok(()),
        }
    }
}

/// Implement Model for Arc<dyn Model> to allow trait object usage in ReactLoop.
/// This delegates all calls to the inner trait object.
#[async_trait::async_trait]
impl Model for Arc<dyn Model + Send + Sync> {
    fn capabilities(&self) -> &ModelCapabilities {
        (**self).capabilities()
    }

    fn model_id(&self) -> &str {
        (**self).model_id()
    }

    async fn complete(
        &self,
        messages: &[ModelMessage],
        params: &GenerationParams,
        tools: Option<&[ToolSpec]>,
    ) -> Result<ModelResponse, ModelError> {
        (**self).complete(messages, params, tools).await
    }

    async fn stream(
        &self,
        messages: &[ModelMessage],
        params: &GenerationParams,
        tools: Option<&[ToolSpec]>,
    ) -> Result<
        Pin<Box<dyn Stream<Item = Result<ModelStreamChunk, ModelError>> + Send + 'static>>,
        ModelError,
    > {
        (**self).stream(messages, params, tools).await
    }

    async fn compact_native(
        &self,
        request: NativeCompactionRequest,
    ) -> Result<Option<NativeCompactionResponse>, ModelError> {
        (**self).compact_native(request).await
    }

    fn require_capability(&self, capability: &str) -> Result<(), ModelError> {
        (**self).require_capability(capability)
    }
}

/// Context window from which a Small-tier model gets Mid-sized resources.
pub const ROOMY_CONTEXT: usize = 32_000;

/// Default generation parameters per tier.
pub fn default_generation_params(tier: ModelTier) -> GenerationParams {
    match tier {
        ModelTier::Small => GenerationParams {
            temperature: Some(0.2),
            max_tokens: Some(2048),
            stop_sequences: None,
            top_p: Some(0.9),
            ..Default::default()
        },
        ModelTier::Mid => GenerationParams {
            temperature: Some(0.5),
            max_tokens: Some(4096),
            stop_sequences: None,
            top_p: Some(0.95),
            ..Default::default()
        },
        ModelTier::Frontier => GenerationParams {
            temperature: Some(0.7),
            max_tokens: Some(8192),
            stop_sequences: None,
            top_p: Some(0.95),
            ..Default::default()
        },
    }
}

/// System prompt templates per tier.
pub fn system_prompt_template(tier: ModelTier) -> &'static str {
    match tier {
        ModelTier::Small => include_str!("../../assets/prompts/small_system_prompt.txt"),
        ModelTier::Mid => include_str!("../../assets/prompts/mid_system_prompt.txt"),
        ModelTier::Frontier => include_str!("../../assets/prompts/frontier_system_prompt.txt"),
    }
}
