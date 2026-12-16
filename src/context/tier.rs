//! Model tier configuration — generation parameters, selective-context limits,
//! thinking replay and tool output caps per tier.
//!
//! Which tools a tier sees is decided only by [`crate::tool::builtin_registry`];
//! system prompts live in `assets/prompts/` and never list tools.

use crate::context::selective::SelectiveContextConfig;
use crate::model::{GenerationParams, ModelCapabilities, ModelTier};

/// Configuration derived from model tier.
#[derive(Debug, Clone)]
pub struct TierConfig {
    /// The model tier.
    pub tier: ModelTier,
    /// Default generation parameters for this tier.
    pub generation_params: GenerationParams,
    /// Selective context configuration.
    pub selective_context: SelectiveContextConfig,
    /// Whether to include the thinking channel in context. Set by [`TierConfig::from_capabilities`]
    /// from the thinking capability and window size; the tier defaults only apply without it.
    pub replay_thinking: bool,
    /// Maximum bytes of a tool result shown to the model (head/tail truncated).
    pub tool_output_cap: usize,
}

impl TierConfig {
    /// Get the tier configuration for a given tier.
    pub fn for_tier(tier: ModelTier) -> Self {
        match tier {
            ModelTier::Small => Self::small(),
            ModelTier::Mid => Self::mid(),
            ModelTier::Frontier => Self::frontier(),
        }
    }

    /// Small model tier configuration (4k-32k context, limited/no native function calling).
    fn small() -> Self {
        Self {
            tier: ModelTier::Small,
            generation_params: GenerationParams {
                temperature: Some(0.2),
                max_tokens: Some(2048),
                stop_sequences: None,
                top_p: Some(0.9),
                ..Default::default()
            },
            selective_context: SelectiveContextConfig {
                max_files: 5,
                max_tokens_per_file: 1000,
                ..Default::default()
            },
            replay_thinking: false,
            tool_output_cap: 4_000,
        }
    }

    /// Mid-tier model tier configuration (32k-128k context, native function calling).
    fn mid() -> Self {
        Self {
            tier: ModelTier::Mid,
            generation_params: GenerationParams {
                temperature: Some(0.5),
                max_tokens: Some(4096),
                stop_sequences: None,
                top_p: Some(0.95),
                ..Default::default()
            },
            selective_context: SelectiveContextConfig {
                max_files: 10,
                max_tokens_per_file: 2000,
                ..Default::default()
            },
            replay_thinking: false,
            tool_output_cap: 10_000,
        }
    }

    /// Frontier model tier configuration (128k+ context, full capabilities).
    fn frontier() -> Self {
        Self {
            tier: ModelTier::Frontier,
            generation_params: GenerationParams {
                temperature: Some(0.7),
                max_tokens: Some(8192),
                stop_sequences: None,
                top_p: Some(0.95),
                ..Default::default()
            },
            selective_context: SelectiveContextConfig {
                max_files: 20,
                max_tokens_per_file: 3000,
                ..Default::default()
            },
            replay_thinking: true,
            tool_output_cap: 20_000,
        }
    }

    /// Create a tier config from model capabilities (allows override from config).
    /// Sampling follows the tier; budgets (output tokens, tool-result cap, selective
    /// context) follow [`ModelCapabilities::resource_tier`], so a weak model with a roomy
    /// window is not starved. The output budget is [`ModelCapabilities::output_budget`],
    /// the same value requests are sent with. Thinking is replayed only when the model
    /// thinks and has a 128k+ window: the tier says how capable a model is, not whether its
    /// reasoning helps on later turns.
    pub fn from_capabilities(capabilities: &ModelCapabilities) -> Self {
        let mut config = Self::for_tier(capabilities.tier);
        let resources = Self::for_tier(capabilities.resource_tier());
        config.generation_params.max_tokens = capabilities.output_budget();
        config.selective_context = resources.selective_context;
        config.tool_output_cap = resources.tool_output_cap;
        config.replay_thinking = capabilities.thinking && capabilities.max_context >= 128_000;
        config
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ModelCapabilities;

    #[test]
    fn test_tier_config_small() {
        let config = TierConfig::for_tier(ModelTier::Small);
        assert_eq!(config.tier, ModelTier::Small);
        assert_eq!(config.generation_params.temperature, Some(0.2));
        assert_eq!(config.generation_params.max_tokens, Some(2048));
        assert!(!config.replay_thinking);
    }

    #[test]
    fn test_tier_config_mid() {
        let config = TierConfig::for_tier(ModelTier::Mid);
        assert_eq!(config.tier, ModelTier::Mid);
        assert_eq!(config.generation_params.temperature, Some(0.5));
        assert_eq!(config.generation_params.max_tokens, Some(4096));
        assert!(!config.replay_thinking);
    }

    #[test]
    fn test_tier_config_frontier() {
        let config = TierConfig::for_tier(ModelTier::Frontier);
        assert_eq!(config.tier, ModelTier::Frontier);
        assert_eq!(config.generation_params.temperature, Some(0.7));
        assert_eq!(config.generation_params.max_tokens, Some(8192));
        assert!(config.replay_thinking);
    }

    #[test]
    fn thinking_replay_needs_thinking_and_a_large_window() {
        let base = ModelCapabilities {
            tier: ModelTier::Frontier,
            thinking: true,
            max_context: 200_000,
            ..Default::default()
        };
        assert!(TierConfig::from_capabilities(&base).replay_thinking);
        let no_thinking = ModelCapabilities {
            thinking: false,
            ..base.clone()
        };
        assert!(!TierConfig::from_capabilities(&no_thinking).replay_thinking);
        let small_window = ModelCapabilities {
            max_context: 64_000,
            ..base.clone()
        };
        assert!(!TierConfig::from_capabilities(&small_window).replay_thinking);
        // A tier that thinks with a large window replays even when it is not Frontier.
        let mid = ModelCapabilities {
            tier: ModelTier::Mid,
            ..base
        };
        assert!(TierConfig::from_capabilities(&mid).replay_thinking);
    }

    #[test]
    fn tool_output_cap_grows_with_tier() {
        let cap = |t| TierConfig::for_tier(t).tool_output_cap;
        assert!(cap(ModelTier::Small) < cap(ModelTier::Mid));
        assert!(cap(ModelTier::Mid) < cap(ModelTier::Frontier));
    }

    #[test]
    fn frontier_output_budget_follows_the_declared_limit() {
        let frontier = |max_context, max_output| ModelCapabilities {
            tier: ModelTier::Frontier,
            max_context,
            max_output,
            ..Default::default()
        };
        // A declared limit below half the window is used as-is, past the old 8k ceiling.
        let big = frontier(1_000_000, 128_000);
        assert_eq!(
            TierConfig::from_capabilities(&big)
                .generation_params
                .max_tokens,
            Some(128_000)
        );
        assert_eq!(big.default_generation_params().max_tokens, Some(128_000));
        // Half the window bounds the budget so input keeps room.
        let tight = frontier(128_000, 128_000);
        assert_eq!(
            TierConfig::from_capabilities(&tight)
                .generation_params
                .max_tokens,
            Some(64_000)
        );
        assert_eq!(tight.default_generation_params().max_tokens, Some(64_000));
        // An unknown declared limit keeps the frontier tier default.
        let unknown = frontier(200_000, 0);
        assert_eq!(
            TierConfig::from_capabilities(&unknown)
                .generation_params
                .max_tokens,
            Some(8192)
        );
    }

    #[test]
    fn output_budget_in_tier_config_matches_the_request_budget() {
        for tier in [ModelTier::Small, ModelTier::Mid, ModelTier::Frontier] {
            for max_context in [8_192, 64_000, 1_000_000] {
                for max_output in [0, 4_096, 16_000, 128_000] {
                    let caps = ModelCapabilities {
                        tier,
                        max_context,
                        max_output,
                        ..Default::default()
                    };
                    assert_eq!(
                        TierConfig::from_capabilities(&caps)
                            .generation_params
                            .max_tokens,
                        caps.default_generation_params().max_tokens,
                        "{tier:?} window {max_context} output {max_output}"
                    );
                }
            }
        }
    }

    #[test]
    fn test_tier_config_from_capabilities() {
        let capabilities = ModelCapabilities {
            tier: ModelTier::Small,
            max_output: 1024,
            temperature_supported: true,
            ..Default::default()
        };
        let config = TierConfig::from_capabilities(&capabilities);
        assert_eq!(config.generation_params.max_tokens, Some(1024));
    }

    #[test]
    fn weak_models_with_roomy_windows_get_mid_budgets_and_small_sampling() {
        let roomy = ModelCapabilities {
            tier: ModelTier::Small,
            max_context: 1_000_000,
            ..Default::default()
        };
        let config = TierConfig::from_capabilities(&roomy);
        let mid = TierConfig::for_tier(ModelTier::Mid);
        assert_eq!(config.tool_output_cap, mid.tool_output_cap);
        assert_eq!(
            config.generation_params.max_tokens,
            mid.generation_params.max_tokens
        );
        assert_eq!(config.generation_params.temperature, Some(0.2));
        let params = roomy.default_generation_params();
        assert_eq!(params.max_tokens, mid.generation_params.max_tokens);
        assert_eq!(params.temperature, Some(0.2));

        let tiny = ModelCapabilities {
            max_context: 8_192,
            ..roomy
        };
        assert_eq!(
            TierConfig::from_capabilities(&tiny).tool_output_cap,
            TierConfig::for_tier(ModelTier::Small).tool_output_cap
        );
        assert_eq!(tiny.default_generation_params().max_tokens, Some(2048));
    }
}
