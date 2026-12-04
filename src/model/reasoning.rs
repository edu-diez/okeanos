use crate::model::registry::ProviderKind;

const LEVELS: &[&str] = &["low", "medium", "high"];
const OPENAI_LEVELS: &[&str] = &["low", "medium", "high", "xhigh"];

/// Small, explicit defaults for reasoning-capable models from built-in providers.
/// Gateways must declare their own list instead of inheriting these guesses.
pub fn bundled_reasoning_levels(
    provider: ProviderKind,
    base_url: &str,
    model_id: &str,
) -> Option<Vec<String>> {
    let id = model_id
        .rsplit('/')
        .next()
        .unwrap_or(model_id)
        .to_ascii_lowercase();
    let levels = match provider {
        ProviderKind::Anthropic if id.starts_with("claude-") => LEVELS,
        ProviderKind::OpenAI
            if id.starts_with("o1")
                || id.starts_with("o3")
                || id.starts_with("o4")
                || id.starts_with("gpt-5") =>
        {
            OPENAI_LEVELS
        }
        ProviderKind::Google if id.starts_with("gemini-2.5") || id.starts_with("gemini-3") => {
            LEVELS
        }
        ProviderKind::OpenAICompatible
            if base_url.to_ascii_lowercase().contains("openrouter.ai")
                && (id.starts_with("o1")
                    || id.starts_with("o3")
                    || id.starts_with("o4")
                    || id.starts_with("gpt-5")
                    || id.starts_with("claude-")
                    || id.starts_with("gemini-2.5")
                    || id.starts_with("gemini-3")
                    || id.contains("deepseek-r1")) =>
        {
            OPENAI_LEVELS
        }
        _ => return None,
    };
    Some(levels.iter().map(|level| (*level).to_string()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_levels_are_limited_to_known_builtin_model_families() {
        assert_eq!(
            bundled_reasoning_levels(ProviderKind::OpenAI, "", "o3-mini").unwrap(),
            ["low", "medium", "high", "xhigh"]
        );
        assert_eq!(
            bundled_reasoning_levels(ProviderKind::Anthropic, "", "claude-sonnet-4").unwrap(),
            ["low", "medium", "high"]
        );
        assert!(
            bundled_reasoning_levels(ProviderKind::OpenAICompatible, "https://gateway.test", "o3")
                .is_none()
        );
    }
}
