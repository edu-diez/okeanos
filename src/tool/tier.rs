//! Tier-appropriate built-in tool sets.
//!
//! One place decides which tools each model tier sees, so every entry point
//! (TUI, headless, RPC, ...) registers an identical, deterministic set.

use crate::model::ModelTier;
use crate::tool::ask::AskTool;
use crate::tool::builtin::{
    DeleteTool, EditFormat, EditTool, GlobTool, GrepTool, JobKillTool, JobOutputTool, ReadTool,
    RunTool, WebFetchTool, WriteTool,
};
use crate::tool::todo::{TodoList, TodoTool};
use crate::tool::tool_trait::ToolRegistry;

/// Build the built-in registry for a model of `tier` with a `max_context` window.
///
/// The tier shapes how tools are presented (Small gets a single-format `edit` schema); the
/// window decides which tools fit ([`ModelTier::resource_tier`]):
/// - Small resources (window under 32k or unknown): `read`, `write`, `edit`, `run`, plus the
///   read-only search tools `grep` and `glob` (so searching never needs an approval-gated
///   `run`).
/// - Otherwise: adds `todo`, `ask`, `delete`, `job_output`, `job_kill`, `web_fetch`, so a weak
///   model with a roomy window is never missing a tool it needs (e.g. polling a background
///   job it started).
pub fn builtin_registry(
    tier: ModelTier,
    max_context: usize,
    edit_format: EditFormat,
    todo_list: &TodoList,
) -> ToolRegistry {
    builtin_registry_inner(tier, max_context, edit_format, todo_list, None)
}

/// Build the tier-appropriate built-ins bound to one session's execution scope.
pub fn builtin_registry_with_workspace(
    tier: ModelTier,
    max_context: usize,
    edit_format: EditFormat,
    todo_list: &TodoList,
    scope: std::sync::Arc<crate::tool::workspace::WorkspaceScope>,
) -> ToolRegistry {
    builtin_registry_inner(tier, max_context, edit_format, todo_list, Some(scope))
}

fn builtin_registry_inner(
    tier: ModelTier,
    max_context: usize,
    edit_format: EditFormat,
    todo_list: &TodoList,
    scope: Option<std::sync::Arc<crate::tool::workspace::WorkspaceScope>>,
) -> ToolRegistry {
    let mut tools = ToolRegistry::new();
    tools.register(match &scope {
        Some(scope) => ReadTool::new().with_workspace_scope(scope.clone()),
        None => ReadTool::new(),
    });
    let edit = match &scope {
        Some(scope) => EditTool::with_format(edit_format).with_workspace_scope(scope.clone()),
        None => EditTool::with_format(edit_format),
    };
    tools.register(if tier == ModelTier::Small {
        edit.simplified()
    } else {
        edit
    });
    tools.register(match &scope {
        Some(scope) => WriteTool::new().with_workspace_scope(scope.clone()),
        None => WriteTool::new(),
    });
    tools.register(match &scope {
        Some(scope) => RunTool::new().with_workspace_scope(scope.clone()),
        None => RunTool::new(),
    });
    tools.register(match &scope {
        Some(scope) => GrepTool::new().with_workspace_scope(scope.clone()),
        None => GrepTool::new(),
    });
    tools.register(match &scope {
        Some(scope) => GlobTool::new().with_workspace_scope(scope.clone()),
        None => GlobTool::new(),
    });
    if tier.resource_tier(max_context) != ModelTier::Small {
        tools.register(TodoTool::new(todo_list.clone()));
        tools.register(AskTool::new());
        tools.register(match &scope {
            Some(scope) => DeleteTool::new().with_workspace_scope(scope.clone()),
            None => DeleteTool::new(),
        });
        tools.register(match &scope {
            Some(scope) => JobOutputTool::with_manager(scope.jobs().clone()),
            None => JobOutputTool::new(),
        });
        tools.register(match &scope {
            Some(scope) => JobKillTool::with_manager(scope.jobs().clone()),
            None => JobKillTool::new(),
        });
        tools.register(WebFetchTool::new());
    }
    tools
}

/// Shrink `tools` in place after a mid-session downgrade to `tier`, so the
/// registry matches what [`builtin_registry`] would have produced. Never adds
/// tools a larger tier would have, and the simplified `edit` keeps the workspace
/// scope of the one it replaces.
pub fn downgrade_registry(
    tools: &mut ToolRegistry,
    tier: ModelTier,
    max_context: usize,
    edit_format: EditFormat,
) {
    if tier != ModelTier::Small {
        return;
    }
    if let Some(edit) = tools.get("edit")
        && let Some(current) = edit.as_any().downcast_ref::<EditTool>()
    {
        let simplified = EditTool::with_format(edit_format).simplified();
        match current.workspace_scope() {
            Some(scope) => tools.register(simplified.with_workspace_scope(scope.clone())),
            None => tools.register(simplified),
        }
    }
    if tier.resource_tier(max_context) != ModelTier::Small {
        return;
    }
    for name in [
        "todo",
        "ask",
        "delete",
        "job_output",
        "job_kill",
        "web_fetch",
    ] {
        tools.remove(name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TINY: usize = 8_192;
    const ROOMY: usize = 1_000_000;

    fn names(tier: ModelTier, max_context: usize) -> Vec<String> {
        builtin_registry(tier, max_context, EditFormat::StrReplace, &TodoList::new())
            .specs()
            .into_iter()
            .map(|s| s.name)
            .collect()
    }

    fn sorted(reg: &ToolRegistry) -> Vec<String> {
        let mut got: Vec<String> = reg.specs().into_iter().map(|s| s.name).collect();
        got.sort();
        got
    }

    #[test]
    fn downgrade_matches_the_small_registry_for_the_window() {
        for max_context in [TINY, ROOMY] {
            let mut reg = builtin_registry(
                ModelTier::Mid,
                max_context,
                EditFormat::Diff,
                &TodoList::new(),
            );
            downgrade_registry(
                &mut reg,
                ModelTier::Small,
                max_context,
                EditFormat::StrReplace,
            );
            assert_eq!(sorted(&reg), {
                let mut want = names(ModelTier::Small, max_context);
                want.sort();
                want
            });
            let edit = reg.specs().into_iter().find(|s| s.name == "edit").unwrap();
            assert!(edit.input_schema.get("oneOf").is_none());
        }
    }

    #[test]
    fn downgrade_keeps_the_edit_workspace_scope() {
        let dir = tempfile::tempdir().unwrap();
        let scope = crate::tool::workspace::WorkspaceScope::new(
            dir.path(),
            Vec::new(),
            Default::default(),
            true,
            None,
        )
        .unwrap();
        let mut reg = builtin_registry_with_workspace(
            ModelTier::Mid,
            ROOMY,
            EditFormat::Diff,
            &TodoList::new(),
            scope.clone(),
        );
        downgrade_registry(&mut reg, ModelTier::Small, ROOMY, EditFormat::StrReplace);
        let edit = reg.get("edit").unwrap();
        let edit = edit.as_any().downcast_ref::<EditTool>().unwrap();
        assert!(std::sync::Arc::ptr_eq(
            edit.workspace_scope().unwrap(),
            &scope
        ));

        let mut without_edit = ToolRegistry::new();
        downgrade_registry(
            &mut without_edit,
            ModelTier::Small,
            ROOMY,
            EditFormat::StrReplace,
        );
        assert!(!without_edit.has("edit"));
    }

    #[test]
    fn small_tier_in_a_tiny_window_is_minimal() {
        assert_eq!(
            names(ModelTier::Small, TINY),
            ["edit", "glob", "grep", "read", "run", "write"]
        );
        assert_eq!(names(ModelTier::Small, 0), names(ModelTier::Small, TINY));
    }

    #[test]
    fn small_tier_edit_schema_is_simplified_at_any_window() {
        for max_context in [TINY, ROOMY] {
            let reg = builtin_registry(
                ModelTier::Small,
                max_context,
                EditFormat::StrReplace,
                &TodoList::new(),
            );
            let edit = reg.specs().into_iter().find(|s| s.name == "edit").unwrap();
            assert!(edit.input_schema.get("oneOf").is_none());
        }
    }

    #[test]
    fn roomy_windows_get_every_tool_whatever_the_tier() {
        for tier in [ModelTier::Small, ModelTier::Mid, ModelTier::Frontier] {
            let n = names(tier, ROOMY);
            for t in [
                "edit",
                "write",
                "delete",
                "grep",
                "glob",
                "todo",
                "ask",
                "job_output",
                "job_kill",
                "web_fetch",
            ] {
                assert!(n.iter().any(|x| x == t), "{tier:?} missing {t}");
            }
        }
    }
}
