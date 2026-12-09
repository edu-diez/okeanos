//! Names other coding agents use for equivalent tools and arguments.
//!
//! Models are trained on many harnesses (Claude Code's `Bash`/`Write`, Codex's `shell`,
//! Cline's `execute_command`/`write_to_file`, ...) and fall back to those names under
//! pressure. Mapping them is lossless: the call means the same thing, and the canonical
//! call is what gets validated, approved and recorded.

use crate::tool::tool_trait::ToolSpec;
use serde_json::Value;

/// Registered built-in that an unregistered tool name means.
pub fn tool_alias(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase().replace(['-', '.'], "_");
    Some(match lower.as_str() {
        "run"
        | "bash"
        | "shell"
        | "sh"
        | "exec"
        | "execute"
        | "execute_command"
        | "run_command"
        | "run_shell_command"
        | "shell_command"
        | "terminal"
        | "run_terminal_cmd"
        | "run_terminal_command"
        | "command"
        | "cmd"
        | "powershell"
        | "local_shell"
        | "container_exec" => "run",
        "write" | "write_file" | "create_file" | "write_to_file" | "file_write" | "save_file" => {
            "write"
        }
        "read" | "read_file" | "view_file" | "open_file" | "file_read" | "cat" | "view" => "read",
        "edit" | "edit_file" | "str_replace" | "replace_in_file" | "file_edit" | "multiedit" => {
            "edit"
        }
        "grep" | "search" | "search_files" | "grep_search" | "ripgrep" | "rg" | "search_code" => {
            "grep"
        }
        "glob" | "find_files" | "file_search" | "glob_files" => "glob",
        "delete" | "delete_file" | "remove_file" | "rm" => "delete",
        _ => return None,
    })
}

/// `(alias, canonical)` argument keys.
const KEY_ALIASES: &[(&str, &str)] = &[
    ("cmd", "command"),
    ("command_line", "command"),
    ("commandline", "command"),
    ("script", "command"),
    ("arguments", "args"),
    ("argv", "args"),
    ("file_path", "path"),
    ("filepath", "path"),
    ("file", "path"),
    ("filename", "path"),
    ("file_name", "path"),
    ("target_file", "path"),
    ("absolute_path", "path"),
    ("contents", "content"),
    ("file_text", "content"),
    ("text", "content"),
    ("old_string", "old_str"),
    ("new_string", "new_str"),
    ("old_text", "old_str"),
    ("new_text", "new_str"),
    ("search", "old_str"),
    ("replace", "new_str"),
    ("query", "pattern"),
    ("regex", "pattern"),
    ("timeout", "timeout_secs"),
];

/// Rename alias keys to the schema's keys. Only renames when the schema has the
/// canonical key, does not itself define the alias, and the canonical key is absent.
pub fn rename_arg_keys(spec: &ToolSpec, args: &mut Value) {
    let Some(props) = spec
        .input_schema
        .get("properties")
        .and_then(Value::as_object)
    else {
        return;
    };
    let Some(obj) = args.as_object_mut() else {
        return;
    };
    for (alias, canonical) in KEY_ALIASES {
        if props.contains_key(*canonical)
            && !props.contains_key(*alias)
            && !obj.contains_key(*canonical)
            && let Some(value) = obj.remove(*alias)
        {
            obj.insert((*canonical).to_string(), value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keys_are_renamed_only_into_schema_fields_that_are_missing() {
        let spec = ToolSpec::new(
            "edit",
            "d",
            json!({"type": "object", "properties": {
                "path": {"type": "string"}, "old_str": {"type": "string"},
                "new_str": {"type": "string"}}}),
        );
        let mut args = json!({"file_path": "a", "old_string": "x", "new_string": "y"});
        rename_arg_keys(&spec, &mut args);
        assert_eq!(args, json!({"path": "a", "old_str": "x", "new_str": "y"}));

        let mut both = json!({"path": "a", "file": "b"});
        rename_arg_keys(&spec, &mut both);
        assert_eq!(both, json!({"path": "a", "file": "b"}));
    }

    #[test]
    fn other_agents_tool_names_map_to_builtins() {
        for (name, want) in [
            ("Bash", "run"),
            ("execute_command", "run"),
            ("container.exec", "run"),
            ("Write", "write"),
            ("write_to_file", "write"),
            ("read_file", "read"),
            ("str_replace", "edit"),
        ] {
            assert_eq!(tool_alias(name), Some(want), "{name}");
        }
        assert_eq!(tool_alias("deploy"), None);
    }
}
