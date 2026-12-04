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

/// Build the built-in registry for `tier`.
///
/// - Small: `read`, `edit` (single-format schema), `run`, plus the read-only search tools
///   `grep` and `glob` (so searching never needs an approval-gated `run`).
/// - Mid/Frontier: adds `todo`, `ask`, `write`, `delete`, `job_output`, `job_kill`; `edit`
///   is available everywhere so targeted changes never need a full rewrite.
pub fn builtin_registry(
    tier: ModelTier,
    edit_format: EditFormat,
    todo_list: &TodoList,
) -> ToolRegistry {
    builtin_registry_inner(tier, edit_format, todo_list, None)
}

/// Build the tier-appropriate built-ins bound to one session's execution scope.
pub fn builtin_registry_with_workspace(
    tier: ModelTier,
    edit_format: EditFormat,
    todo_list: &TodoList,
    scope: std::sync::Arc<crate::tool::workspace::WorkspaceScope>,
) -> ToolRegistry {
    builtin_registry_inner(tier, edit_format, todo_list, Some(scope))
}

fn builtin_registry_inner(
    tier: ModelTier,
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
    if tier != ModelTier::Small {
        tools.register(TodoTool::new(todo_list.clone()));
        tools.register(AskTool::new());
        tools.register(match &scope {
            Some(scope) => WriteTool::new().with_workspace_scope(scope.clone()),
            None => WriteTool::new(),
        });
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
/// tools a larger tier would have.
pub fn downgrade_registry(tools: &mut ToolRegistry, tier: ModelTier, edit_format: EditFormat) {
    if tier != ModelTier::Small {
        return;
    }
    for name in [
        "todo",
        "ask",
        "write",
        "delete",
        "job_output",
        "job_kill",
        "web_fetch",
    ] {
        tools.remove(name);
    }
    tools.register(EditTool::with_format(edit_format).simplified());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downgrade_matches_small_registry() {
        let mut reg = builtin_registry(ModelTier::Mid, EditFormat::Diff, &TodoList::new());
        downgrade_registry(&mut reg, ModelTier::Small, EditFormat::StrReplace);
        let mut got: Vec<String> = reg.specs().into_iter().map(|s| s.name).collect();
        got.sort();
        assert_eq!(got, ["edit", "glob", "grep", "read", "run"]);
        let edit = reg.specs().into_iter().find(|s| s.name == "edit").unwrap();
        assert!(edit.input_schema.get("oneOf").is_none());
    }

    fn names(tier: ModelTier) -> Vec<String> {
        builtin_registry(tier, EditFormat::StrReplace, &TodoList::new())
            .specs()
            .into_iter()
            .map(|s| s.name)
            .collect()
    }

    #[test]
    fn small_tier_is_minimal() {
        assert_eq!(
            names(ModelTier::Small),
            ["edit", "glob", "grep", "read", "run"]
        );
    }

    #[test]
    fn small_tier_edit_schema_is_simplified() {
        let reg = builtin_registry(ModelTier::Small, EditFormat::StrReplace, &TodoList::new());
        let edit = reg.specs().into_iter().find(|s| s.name == "edit").unwrap();
        assert!(edit.input_schema.get("oneOf").is_none());
    }

    #[test]
    fn larger_tiers_get_edit_and_search() {
        for tier in [ModelTier::Mid, ModelTier::Frontier] {
            let n = names(tier);
            for t in [
                "edit",
                "write",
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
