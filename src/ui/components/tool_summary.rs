//! One-line summaries of tool calls for the conversation rows: what the call acts on
//! (a path, a search pattern, a command) instead of an opaque call id.

use serde_json::Value;

/// Argument names worth showing for a tool without a dedicated summary, most telling first.
const GENERIC_KEYS: &[&str] = &[
    "path",
    "file",
    "command",
    "pattern",
    "query",
    "question",
    "url",
    "name",
    "id",
    "description",
    "task",
    "prompt",
];

/// What a call does, in a few words: `src/lib.rs`, `"TODO" in src`, `cargo test --lib`.
/// Empty when the arguments say nothing readable. Not width-limited or sanitized; the
/// caller flattens it to one row.
pub fn summarize(name: &str, args: &Value) -> String {
    let text = |key: &str| {
        args.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
    };
    let specific = match name {
        "grep" => text("pattern").map(|pattern| match text("path").or_else(|| text("glob")) {
            Some(place) => format!("\"{pattern}\" in {place}"),
            None => format!("\"{pattern}\""),
        }),
        "glob" => text("pattern").map(|pattern| match text("path") {
            Some(dir) => format!("{pattern} in {dir}"),
            None => pattern.to_string(),
        }),
        "run" => text("command").map(|command| {
            let rest = args
                .get("args")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str);
            std::iter::once(command)
                .chain(rest)
                .collect::<Vec<_>>()
                .join(" ")
        }),
        _ => None,
    };
    if let Some(summary) = specific {
        return summary;
    }
    if let Some(value) = GENERIC_KEYS.iter().find_map(|key| text(key)) {
        return value.to_string();
    }
    match args {
        Value::Object(map) if !map.is_empty() => args.to_string(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn built_in_tools_show_what_they_act_on() {
        assert_eq!(
            summarize("read", &json!({"path": "src/lib.rs", "limit": 20})),
            "src/lib.rs"
        );
        assert_eq!(
            summarize("grep", &json!({"pattern": "fn main", "path": "src"})),
            "\"fn main\" in src"
        );
        assert_eq!(
            summarize("grep", &json!({"pattern": "x", "glob": "*.rs"})),
            "\"x\" in *.rs"
        );
        assert_eq!(summarize("glob", &json!({"pattern": "**/*.rs"})), "**/*.rs");
        assert_eq!(
            summarize(
                "run",
                &json!({"command": "cargo", "args": ["test", "--lib"]})
            ),
            "cargo test --lib"
        );
    }

    #[test]
    fn unknown_tools_fall_back_to_a_telling_argument_or_the_json() {
        assert_eq!(
            summarize("mcp_search", &json!({"limit": 3, "query": "rust"})),
            "rust"
        );
        assert_eq!(summarize("mcp_x", &json!({"limit": 3})), "{\"limit\":3}");
        assert_eq!(summarize("todo", &json!({})), "");
        assert_eq!(summarize("todo", &Value::Null), "");
    }
}
