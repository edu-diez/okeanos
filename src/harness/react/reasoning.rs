use crate::events::Status;
use crate::model::{ModelCapabilities, ReasoningLevel};
use std::sync::{Arc, RwLock};

#[derive(Debug, Default)]
struct ReasoningSnapshot {
    levels: Vec<String>,
    level: Option<ReasoningLevel>,
    status: Option<Status>,
}

/// Session-local reasoning selection shared with interactive and RPC controls.
#[derive(Debug, Clone, Default)]
pub struct ReasoningControl {
    snapshot: Arc<RwLock<ReasoningSnapshot>>,
}

impl ReasoningControl {
    pub fn new(capabilities: &ModelCapabilities, level: Option<ReasoningLevel>) -> Self {
        Self {
            snapshot: Arc::new(RwLock::new(ReasoningSnapshot {
                levels: capabilities.reasoning_levels.clone(),
                level,
                status: None,
            })),
        }
    }

    pub fn levels(&self) -> Vec<String> {
        self.snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .levels
            .clone()
    }

    pub fn current(&self) -> Option<ReasoningLevel> {
        self.snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .level
            .clone()
    }

    /// Validate and set a level (`default` clears the session override).
    pub fn set(&self, value: &str) -> Result<Option<Status>, String> {
        let mut snapshot = self
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let level = if value == "default" {
            None
        } else if snapshot.levels.iter().any(|supported| supported == value) {
            Some(ReasoningLevel::new(value))
        } else {
            return Err(format!(
                "unsupported reasoning level '{value}'. Valid levels: {}",
                std::iter::once("default".to_string())
                    .chain(snapshot.levels.iter().cloned())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        };
        snapshot.level = level.clone();
        let mut status = snapshot.status.clone();
        if let Some(status) = &mut status {
            status.reasoning = level.map(|level| level.to_string());
            snapshot.status = Some(status.clone());
        }
        Ok(status)
    }

    /// Replace accepted levels after a model switch; reset an incompatible choice.
    pub fn set_model_capabilities(
        &self,
        capabilities: &ModelCapabilities,
    ) -> (bool, Option<Status>) {
        let mut snapshot = self
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        snapshot.levels = capabilities.reasoning_levels.clone();
        let reset = snapshot
            .level
            .as_ref()
            .is_some_and(|level| !snapshot.levels.iter().any(|item| item == level.as_str()));
        if reset {
            snapshot.level = None;
            if let Some(status) = &mut snapshot.status {
                status.reasoning = None;
            }
        }
        (reset, snapshot.status.clone())
    }

    pub fn update_status(&self, mut status: Status) -> Status {
        let mut snapshot = self
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        status.reasoning = snapshot.level.as_ref().map(ToString::to_string);
        snapshot.status = Some(status.clone());
        status
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_levels_and_clears_an_incompatible_model_selection() {
        let capabilities = ModelCapabilities {
            reasoning_levels: vec!["xhigh".into(), "max".into()],
            ..ModelCapabilities::default()
        };
        let control = ReasoningControl::new(&capabilities, None);

        assert!(control.set("invalid").unwrap_err().contains("xhigh, max"));
        control.set("xhigh").unwrap();
        assert_eq!(control.current().unwrap().as_str(), "xhigh");
        let next_capabilities = ModelCapabilities {
            reasoning_levels: vec!["high".into()],
            ..ModelCapabilities::default()
        };
        let (reset, _) = control.set_model_capabilities(&next_capabilities);
        assert!(reset);
        assert!(control.current().is_none());
    }

    #[test]
    fn compatible_model_switch_keeps_the_session_level() {
        let capabilities = ModelCapabilities {
            reasoning_levels: vec!["high".into()],
            ..ModelCapabilities::default()
        };
        let control = ReasoningControl::new(&capabilities, Some(ReasoningLevel::new("high")));
        let (reset, _) = control.set_model_capabilities(&capabilities);
        assert!(!reset);
        assert_eq!(control.current().unwrap().as_str(), "high");
    }
}
