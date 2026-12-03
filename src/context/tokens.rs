//! Approximate token counting and cost estimation.

use std::collections::HashMap;

/// Approximate token counter using a simple character-based heuristic.
/// This is an estimate, not provider-authoritative.
#[derive(Debug, Clone, Copy, Default)]
pub struct TokenCounter;

impl TokenCounter {
    /// Estimate tokens from text.
    /// Rough approximation: ~4 characters per token for English text.
    pub fn count(&self, text: &str) -> usize {
        if text.is_empty() {
            return 0;
        }
        // Simple heuristic: ~4 chars per token
        // Add a small overhead for message formatting
        text.len().div_ceil(4)
    }

    /// Estimate tokens for a conversation message.
    pub fn count_message(&self, role: &str, content: &str) -> usize {
        let role_tokens = match role {
            "system" => 10,
            "user" => 5,
            "assistant" => 5,
            "tool" => 5,
            _ => 5,
        };
        role_tokens + self.count(content)
    }

    /// Estimate tokens for a full conversation message, including the tool-call
    /// names and arguments that are sent to the provider alongside the content.
    pub fn count_event_message(&self, msg: &crate::events::Message) -> usize {
        let mut tokens = self.count_message(&msg.role.to_string(), &msg.content);
        if let Some(calls) = &msg.tool_calls {
            for call in calls {
                tokens += self.count(&call.name) + self.count(&call.args.to_string());
            }
        }
        tokens
    }

    /// Estimate tokens for a list of messages.
    pub fn count_messages(&self, messages: &[(String, String)]) -> usize {
        messages
            .iter()
            .map(|(role, content)| self.count_message(role, content))
            .sum()
    }
}

/// Cost estimate for a model interaction.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CostEstimate {
    pub input_tokens: usize,
    pub output_tokens: usize,
    pub input_cost_usd: f64,
    pub output_cost_usd: f64,
}

impl CostEstimate {
    pub fn total_cost_usd(&self) -> f64 {
        self.input_cost_usd + self.output_cost_usd
    }

    pub fn total_tokens(&self) -> usize {
        self.input_tokens + self.output_tokens
    }
}

/// Per-model pricing (USD per 1M tokens).
/// These are estimates and should be configured per-model.
#[derive(Debug, Clone)]
pub struct ModelPricing {
    pub input_per_million: f64,
    pub output_per_million: f64,
    pub cache_read_per_million: Option<f64>,
    pub cache_write_per_million: Option<f64>,
}

impl Default for ModelPricing {
    fn default() -> Self {
        Self {
            input_per_million: 0.0,
            output_per_million: 0.0,
            cache_read_per_million: None,
            cache_write_per_million: None,
        }
    }
}

/// Pricing table for known models.
pub fn default_pricing_table() -> HashMap<String, ModelPricing> {
    let mut table = HashMap::new();
    // OpenAI models (approximate)
    table.insert(
        "gpt-4o".to_string(),
        ModelPricing {
            input_per_million: 2.50,
            output_per_million: 10.00,
            ..Default::default()
        },
    );
    table.insert(
        "gpt-4o-mini".to_string(),
        ModelPricing {
            input_per_million: 0.15,
            output_per_million: 0.60,
            ..Default::default()
        },
    );
    table.insert(
        "gpt-4-turbo".to_string(),
        ModelPricing {
            input_per_million: 10.00,
            output_per_million: 30.00,
            ..Default::default()
        },
    );
    table.insert(
        "gpt-3.5-turbo".to_string(),
        ModelPricing {
            input_per_million: 0.50,
            output_per_million: 1.50,
            ..Default::default()
        },
    );
    // Anthropic models (approximate)
    table.insert(
        "claude-3-5-sonnet".to_string(),
        ModelPricing {
            input_per_million: 3.00,
            output_per_million: 15.00,
            ..Default::default()
        },
    );
    table.insert(
        "claude-3-haiku".to_string(),
        ModelPricing {
            input_per_million: 0.25,
            output_per_million: 1.25,
            ..Default::default()
        },
    );
    table
}

/// Estimate cost for a model interaction.
pub fn estimate_cost(
    model_id: &str,
    input_tokens: usize,
    output_tokens: usize,
    pricing_table: &HashMap<String, ModelPricing>,
) -> CostEstimate {
    let pricing = pricing_table.get(model_id).cloned().unwrap_or_default();
    estimate_cost_with_rates(model_id, input_tokens, output_tokens, 0, 0, &pricing)
}

/// Estimate model usage with cache-read and cache-write prompt token subsets.
pub fn estimate_cost_with_cache(
    model_id: &str,
    input_tokens: usize,
    output_tokens: usize,
    cache_read_tokens: usize,
    cache_write_tokens: usize,
    pricing_table: &HashMap<String, ModelPricing>,
) -> CostEstimate {
    let pricing = pricing_table.get(model_id).cloned().unwrap_or_default();
    estimate_cost_with_rates(
        model_id,
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
        &pricing,
    )
}

/// Estimate cost using an already-resolved model price.
pub fn estimate_cost_with_rates(
    model_id: &str,
    input_tokens: usize,
    output_tokens: usize,
    cache_read_tokens: usize,
    cache_write_tokens: usize,
    pricing: &ModelPricing,
) -> CostEstimate {
    let cache_read_tokens = cache_read_tokens.min(input_tokens);
    let cache_write_tokens = cache_write_tokens.min(input_tokens.saturating_sub(cache_read_tokens));
    let uncached_tokens = input_tokens.saturating_sub(cache_read_tokens + cache_write_tokens);

    let cache_read_rate = pricing.cache_read_per_million.unwrap_or_else(|| {
        if cache_read_tokens > 0 {
            tracing::warn!(
                model = %model_id,
                "cache-read pricing is unavailable; estimating cached input at the plain input rate"
            );
        }
        pricing.input_per_million
    });
    let cache_write_rate = pricing.cache_write_per_million.unwrap_or_else(|| {
        if cache_write_tokens > 0 {
            tracing::warn!(
                model = %model_id,
                "cache-write pricing is unavailable; estimating cached input at the plain input rate"
            );
        }
        pricing.input_per_million
    });

    let input_cost_usd = (uncached_tokens as f64 / 1_000_000.0) * pricing.input_per_million
        + (cache_read_tokens as f64 / 1_000_000.0) * cache_read_rate
        + (cache_write_tokens as f64 / 1_000_000.0) * cache_write_rate;
    let output_cost_usd = (output_tokens as f64 / 1_000_000.0) * pricing.output_per_million;

    CostEstimate {
        input_tokens,
        output_tokens,
        input_cost_usd,
        output_cost_usd,
    }
}

/// Trait for getting pricing; allows custom pricing per model.
pub trait PricingProvider {
    fn pricing(&self, model_id: &str) -> ModelPricing;
}

impl PricingProvider for HashMap<String, ModelPricing> {
    fn pricing(&self, model_id: &str) -> ModelPricing {
        self.get(model_id).cloned().unwrap_or_default()
    }
}
