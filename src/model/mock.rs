use crate::events::ToolCall;
use crate::model::model_trait::{
    GenerationParams, Model, ModelCapabilities, ModelError, ModelMessage, ModelResponse,
    ModelStreamChunk, ModelTier, Usage,
};
use crate::tool::builtin::EditFormat;
use crate::tool::tool_trait::ToolSpec;
use async_stream::stream;
use async_trait::async_trait;
use futures::Stream;
use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

/// A mock model for testing that returns pre-programmed responses.
pub struct MockModel {
    capabilities: ModelCapabilities,
    model_id: String,
    responses: Arc<Mutex<VecDeque<MockResponse>>>,
    streaming: bool,
    /// `max_tokens` of every request, in order.
    max_tokens_seen: Arc<Mutex<Vec<Option<usize>>>>,
    tool_names_seen: Arc<Mutex<Vec<Vec<String>>>>,
}

/// A pre-programmed response for the mock model.
#[derive(Debug, Clone)]
pub struct MockResponse {
    pub content: String,
    pub tool_calls: Option<Vec<ToolCall>>,
    pub thinking: Option<String>,
    pub usage: Option<Usage>,
    pub should_error: Option<ModelError>,
    /// Report the reply as cut off by the output-token limit.
    pub truncated: bool,
}

impl MockModel {
    /// Create a new mock model with the given capabilities.
    pub fn new(capabilities: ModelCapabilities, model_id: impl Into<String>) -> Self {
        Self {
            capabilities,
            model_id: model_id.into(),
            responses: Arc::new(Mutex::new(VecDeque::new())),
            streaming: false,
            max_tokens_seen: Arc::default(),
            tool_names_seen: Arc::default(),
        }
    }

    /// `max_tokens` requested by each call so far.
    pub fn requested_max_tokens(&self) -> Vec<Option<usize>> {
        self.max_tokens_seen.lock().unwrap().clone()
    }

    /// Native tool names advertised on each request.
    pub fn requested_tool_names(&self) -> Vec<Vec<String>> {
        self.tool_names_seen.lock().unwrap().clone()
    }

    /// Mark a response as cut off by the output-token limit.
    pub fn truncated(mut response: MockResponse) -> MockResponse {
        response.truncated = true;
        response
    }

    fn next_response(
        &self,
        params: &GenerationParams,
        tools: Option<&[ToolSpec]>,
    ) -> Result<MockResponse, ModelError> {
        self.max_tokens_seen.lock().unwrap().push(params.max_tokens);
        self.tool_names_seen.lock().unwrap().push(
            tools
                .unwrap_or_default()
                .iter()
                .map(|tool| tool.name.clone())
                .collect(),
        );
        let response = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(MockResponse {
                content: "Mock response (queue empty)".into(),
                tool_calls: None,
                thinking: None,
                usage: Some(Usage {
                    prompt_tokens: 0,
                    completion_tokens: 10,
                    total_tokens: 10,
                    ..Default::default()
                }),
                should_error: None,
                truncated: false,
            });
        match response.should_error {
            Some(err) => Err(err),
            None => Ok(response),
        }
    }

    /// Create a mock model with small tier defaults.
    pub fn small(model_id: impl Into<String>) -> Self {
        Self::new(
            ModelCapabilities {
                tool_calling: false,
                structured_output: false,
                thinking: false,
                reasoning_levels: Vec::new(),
                max_context: 4096,
                max_output: 2048,
                temperature_supported: true,
                vision: false,
                tier: ModelTier::Small,
                edit_format: EditFormat::WholeFile,
            },
            model_id,
        )
    }

    /// Create a mock model with frontier tier defaults.
    pub fn frontier(model_id: impl Into<String>) -> Self {
        Self::new(
            ModelCapabilities {
                tool_calling: true,
                structured_output: true,
                thinking: true,
                reasoning_levels: Vec::new(),
                max_context: 128000,
                max_output: 8192,
                temperature_supported: true,
                vision: false,
                tier: ModelTier::Frontier,
                edit_format: EditFormat::Diff,
            },
            model_id,
        )
    }

    /// Push a response to the queue (returns in FIFO order).
    pub fn push_response(&self, response: MockResponse) {
        self.responses.lock().unwrap().push_back(response);
    }

    /// Push multiple responses at once.
    pub fn push_responses(&self, responses: Vec<MockResponse>) {
        let mut queue = self.responses.lock().unwrap();
        for r in responses {
            queue.push_back(r);
        }
    }

    /// Enable or disable streaming mode.
    pub fn set_streaming(&mut self, streaming: bool) {
        self.streaming = streaming;
    }

    /// Get the number of remaining responses.
    pub fn remaining_responses(&self) -> usize {
        self.responses.lock().unwrap().len()
    }

    /// Create a mock response with just text content.
    pub fn text_response(content: impl Into<String>) -> MockResponse {
        let content_str: String = content.into();
        MockResponse {
            content: content_str.clone(),
            tool_calls: None,
            thinking: None,
            usage: Some(Usage {
                prompt_tokens: 100,
                completion_tokens: content_str.len() / 4,
                total_tokens: 100 + content_str.len() / 4,
                ..Default::default()
            }),
            should_error: None,
            truncated: false,
        }
    }

    /// Create a mock response with tool calls.
    pub fn tool_call_response(
        content: impl Into<String>,
        tool_calls: Vec<ToolCall>,
    ) -> MockResponse {
        let content_str: String = content.into();
        MockResponse {
            content: content_str,
            tool_calls: Some(tool_calls),
            thinking: None,
            usage: Some(Usage {
                prompt_tokens: 100,
                completion_tokens: 50,
                total_tokens: 150,
                ..Default::default()
            }),
            should_error: None,
            truncated: false,
        }
    }

    /// Create a mock response that returns an error.
    pub fn error_response(error: ModelError) -> MockResponse {
        MockResponse {
            content: String::new(),
            tool_calls: None,
            thinking: None,
            usage: None,
            should_error: Some(error),
            truncated: false,
        }
    }

    /// Create a mock response with rate limit error.
    pub fn rate_limit_error(retry_after_sec: u64) -> MockResponse {
        Self::error_response(ModelError::RateLimited { retry_after_sec })
    }

    /// Create a mock response with context length exceeded error.
    pub fn context_length_error(msg: impl Into<String>) -> MockResponse {
        Self::error_response(ModelError::ContextLengthExceeded(msg.into()))
    }
}

#[async_trait]
impl Model for MockModel {
    fn capabilities(&self) -> &ModelCapabilities {
        &self.capabilities
    }

    fn model_id(&self) -> &str {
        &self.model_id
    }

    async fn complete(
        &self,
        _messages: &[ModelMessage],
        params: &GenerationParams,
        tools: Option<&[ToolSpec]>,
    ) -> Result<ModelResponse, ModelError> {
        let response = self.next_response(params, tools)?;

        Ok(ModelResponse {
            content: response.content,
            tool_calls: response.tool_calls,
            thinking: response.thinking,
            reasoning: Vec::new(),
            usage: response.usage,
        })
    }

    async fn stream(
        &self,
        _messages: &[ModelMessage],
        params: &GenerationParams,
        tools: Option<&[ToolSpec]>,
    ) -> Result<
        Pin<Box<dyn Stream<Item = Result<ModelStreamChunk, ModelError>> + Send + 'static>>,
        ModelError,
    > {
        let response = self.next_response(params, tools)?;
        let truncated = response.truncated;

        let content = response.content;
        let chunk_size = if self.streaming {
            10
        } else {
            content.len().max(1)
        };

        let total_chunks = content.len().div_ceil(chunk_size);
        let streaming = self.streaming;

        // Create a stream that yields control between chunks when streaming is enabled
        let chunk_stream = stream! {
            if content.is_empty() {
                // Tool-call-only responses have no text; still emit the terminal chunk.
                yield Ok(ModelStreamChunk {
                    tool_calls: response.tool_calls.clone(),
                    thinking: response.thinking.clone(),
                    finished: true,
                    usage: response.usage.clone(),
                    truncated,
                    ..Default::default()
                });
            }
            for (i, chunk) in content.as_bytes().chunks(chunk_size).enumerate() {
                let delta = String::from_utf8_lossy(chunk).to_string();
                let finished = i == total_chunks - 1;
                yield Ok(ModelStreamChunk {
                    delta,
                    tool_calls: if finished {
                        response.tool_calls.clone()
                    } else {
                        None
                    },
                    thinking: if finished {
                        response.thinking.clone()
                    } else {
                        None
                    },
                    finished,
                    usage: if finished { response.usage.clone() } else { None },
                    truncated: finished && truncated,
                    ..Default::default()
                });

                // Yield control between chunks when streaming to allow interruption
                if streaming {
                    tokio::task::yield_now().await;
                }
            }
        };

        Ok(Box::pin(chunk_stream))
    }
}
