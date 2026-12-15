//! Learned per-model tier adjustments (M39e) and the tier-prompt record.
//!
//! When a model's tool-call validity stays low, the loop lowers its effective
//! tier for the session and records the downgrade here. A learned tier only
//! applies at startup once downgrades were recorded in [`CONFIRM_SESSIONS`]
//! separate sessions, so one bad session (or a harness bug) can't demote a
//! model permanently. Only downgrades are ever stored; explicit config always
//! wins at the call site.
//!
//! The same file remembers that the interactive tier prompt was answered or
//! dismissed for a model, so the prompt is offered once per model.

use crate::model::ModelTier;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const FILE_NAME: &str = "model_profiles.json";
/// Sessions that must downgrade a model before its learned tier applies.
pub const CONFIRM_SESSIONS: u32 = 2;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
struct Learned {
    /// Lowest tier the loop has seen this model fail at. `None` when only the prompt
    /// record exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tier: Option<ModelTier>,
    #[serde(default)]
    sessions: u32,
    /// The user answered or dismissed the tier prompt for this model.
    #[serde(default, skip_serializing_if = "is_false")]
    prompted: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Entries written before downgrades needed confirmation are a bare tier;
/// they count as one unconfirmed session.
#[derive(Deserialize)]
#[serde(untagged)]
enum Stored {
    Learned(Learned),
    Legacy(ModelTier),
}

/// Default location: `<cache dir>/okeanos/model_profiles.json`.
pub fn default_path() -> Option<PathBuf> {
    Some(dirs::cache_dir()?.join("okeanos").join(FILE_NAME))
}

fn read(path: &Path) -> BTreeMap<String, Learned> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<BTreeMap<String, Stored>>(&t).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|(id, stored)| {
            let learned = match stored {
                Stored::Learned(l) => l,
                Stored::Legacy(tier) => Learned {
                    tier: Some(tier),
                    sessions: 1,
                    prompted: false,
                },
            };
            (id, learned)
        })
        .collect()
}

fn write(path: &Path, profiles: &BTreeMap<String, Learned>) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = serde_json::to_string_pretty(profiles).map_err(std::io::Error::other)?;
    crate::tool::builtin::fsio::atomic_write(path, text.as_bytes())
}

/// Confirmed learned tier for `model_id`, if any.
pub fn load_from(path: &Path, model_id: &str) -> Option<ModelTier> {
    read(path)
        .get(model_id)
        .filter(|l| l.sessions >= CONFIRM_SESSIONS)
        .and_then(|l| l.tier)
}

/// Record that a session lowered `model_id` to `tier`. `new_session` is false
/// for further downgrades within a session already recorded, so one session
/// never confirms a tier on its own. The lowest recorded tier is kept.
pub fn save_to(
    path: &Path,
    model_id: &str,
    tier: ModelTier,
    new_session: bool,
) -> std::io::Result<()> {
    let mut profiles = read(path);
    let entry = profiles.entry(model_id.to_string()).or_default();
    entry.tier = Some(match entry.tier {
        Some(lowest) if lowest.rank() <= tier.rank() => lowest,
        _ => tier,
    });
    if new_session {
        entry.sessions = entry.sessions.saturating_add(1);
    }
    write(path, &profiles)
}

/// Remove the learned tier for one model, keeping its prompt record and the
/// profiles of other models. Returns false when no learned tier was stored.
pub fn reset_from(path: &Path, model_id: &str) -> std::io::Result<bool> {
    let mut profiles = read(path);
    let Some(entry) = profiles.get_mut(model_id) else {
        return Ok(false);
    };
    if entry.tier.is_none() && entry.sessions == 0 {
        return Ok(false);
    }
    if entry.prompted {
        *entry = Learned {
            prompted: true,
            ..Learned::default()
        };
    } else {
        profiles.remove(model_id);
    }
    write(path, &profiles)?;
    Ok(true)
}

/// Whether the tier prompt was already answered or dismissed for `model_id`.
pub fn prompted_before_from(path: &Path, model_id: &str) -> bool {
    read(path).get(model_id).is_some_and(|l| l.prompted)
}

/// Record that the tier prompt was answered or dismissed for `model_id`.
pub fn mark_prompted_from(path: &Path, model_id: &str) -> std::io::Result<()> {
    let mut profiles = read(path);
    profiles.entry(model_id.to_string()).or_default().prompted = true;
    write(path, &profiles)
}

/// [`load_from`] at the default path.
pub fn load(model_id: &str) -> Option<ModelTier> {
    load_from(&default_path()?, model_id)
}

/// Reset the learned tier for a model at the default path.
pub fn reset(model_id: &str) -> std::io::Result<bool> {
    match default_path() {
        Some(path) => reset_from(&path, model_id),
        None => Ok(false),
    }
}

/// [`prompted_before_from`] at the default path.
pub fn prompted_before(model_id: &str) -> bool {
    default_path().is_some_and(|path| prompted_before_from(&path, model_id))
}

/// [`mark_prompted_from`] at the default path. Without a cache directory nothing is
/// stored, so the prompt may return next session.
pub fn mark_prompted(model_id: &str) -> std::io::Result<()> {
    match default_path() {
        Some(path) => mark_prompted_from(&path, model_id),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tier_applies_only_after_downgrades_in_two_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.json");
        assert_eq!(load_from(&path, "m"), None);
        save_to(&path, "m", ModelTier::Mid, true).unwrap();
        save_to(&path, "m", ModelTier::Small, false).unwrap();
        assert_eq!(load_from(&path, "m"), None, "one session never confirms");
        save_to(&path, "m", ModelTier::Mid, true).unwrap();
        assert_eq!(load_from(&path, "m"), Some(ModelTier::Small));
        save_to(&path, "m", ModelTier::Frontier, true).unwrap();
        assert_eq!(load_from(&path, "m"), Some(ModelTier::Small));
    }

    #[test]
    fn legacy_single_session_entries_are_unconfirmed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.json");
        std::fs::write(&path, r#"{"m": "small"}"#).unwrap();
        assert_eq!(load_from(&path, "m"), None);
        save_to(&path, "m", ModelTier::Mid, true).unwrap();
        assert_eq!(load_from(&path, "m"), Some(ModelTier::Small));
    }

    #[test]
    fn reset_removes_only_the_selected_model_profile() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profiles.json");
        for _ in 0..CONFIRM_SESSIONS {
            save_to(&path, "one", ModelTier::Small, true).unwrap();
            save_to(&path, "two", ModelTier::Mid, true).unwrap();
        }

        assert!(reset_from(&path, "one").unwrap());
        assert_eq!(load_from(&path, "one"), None);
        assert_eq!(load_from(&path, "two"), Some(ModelTier::Mid));
        assert!(!reset_from(&path, "missing").unwrap());
    }

    #[test]
    fn prompt_record_survives_a_learned_tier_reset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.json");
        assert!(!prompted_before_from(&path, "m"));
        mark_prompted_from(&path, "m").unwrap();
        assert!(prompted_before_from(&path, "m"));
        // A prompt record alone is not a learned tier.
        assert_eq!(load_from(&path, "m"), None);
        assert!(!reset_from(&path, "m").unwrap(), "nothing learned to reset");

        for _ in 0..CONFIRM_SESSIONS {
            save_to(&path, "m", ModelTier::Small, true).unwrap();
        }
        assert_eq!(load_from(&path, "m"), Some(ModelTier::Small));
        assert!(reset_from(&path, "m").unwrap());
        assert_eq!(load_from(&path, "m"), None);
        assert!(
            prompted_before_from(&path, "m"),
            "a reset keeps the prompt answer"
        );
    }

    #[test]
    fn prompt_record_is_per_model() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.json");
        mark_prompted_from(&path, "one").unwrap();
        assert!(prompted_before_from(&path, "one"));
        assert!(!prompted_before_from(&path, "two"));
    }
}
