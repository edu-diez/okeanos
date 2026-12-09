//! Parsing of native tool-call argument strings.
//!
//! Models often emit almost-valid JSON for large string arguments (source code with raw
//! newlines or `\'` escapes). Those string-escape mistakes are repaired; anything else is
//! reported to validation with the parser's error instead of looking like an empty call.
//! Truncated JSON is never completed, so a cut-off call can't run with partial content.

use serde_json::{Map, Value};

/// Object key carrying the parse error of arguments that are not valid JSON.
/// [`crate::tool::schema_check::check_args`] turns it into an actionable error.
pub const INVALID_ARGUMENTS_KEY: &str = "_okeanos_invalid_arguments";

/// Parse a provider's tool-call argument string. Always returns a JSON object or the
/// value the model sent; never `null`.
pub fn parse_tool_arguments(raw: &str) -> Value {
    parse_tool_arguments_with_repair(
        raw,
        std::env::var_os("OKEANOS_DISABLE_ARGUMENT_REPAIR").is_none(),
    )
}

/// Parse arguments with optional string-escape repair, for isolated ablation tests.
pub fn parse_tool_arguments_with_repair(raw: &str, repair: bool) -> Value {
    if raw.trim().is_empty() {
        return Value::Object(Map::new());
    }
    let error = match serde_json::from_str::<Value>(raw) {
        Ok(value) => return value,
        Err(error) => error,
    };
    if repair
        && let Some(repaired) = repair_string_escapes(raw)
        && let Ok(value) = serde_json::from_str(&repaired)
    {
        return value;
    }
    let mut obj = Map::new();
    obj.insert(
        INVALID_ARGUMENTS_KEY.into(),
        Value::String(error.to_string()),
    );
    Value::Object(obj)
}

/// Escape raw control characters and invalid backslash escapes inside JSON strings.
/// Returns `None` when nothing needed repair.
fn repair_string_escapes(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len() + 16);
    let mut in_string = false;
    let mut changed = false;
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if !in_string {
            in_string = c == '"';
            out.push(c);
            continue;
        }
        match c {
            '"' => {
                in_string = false;
                out.push(c);
            }
            '\\' => match chars.peek() {
                Some('"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't' | 'u') => {
                    out.push(c);
                    out.extend(chars.next());
                }
                Some('\'') => {
                    chars.next();
                    out.push('\'');
                    changed = true;
                }
                _ => {
                    out.push_str("\\\\");
                    changed = true;
                }
            },
            '\n' => {
                out.push_str("\\n");
                changed = true;
            }
            '\r' => {
                out.push_str("\\r");
                changed = true;
            }
            '\t' => {
                out.push_str("\\t");
                changed = true;
            }
            c if c < ' ' => {
                out.push_str(&format!("\\u{:04x}", c as u32));
                changed = true;
            }
            c => out.push(c),
        }
    }
    changed.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn repairs_raw_newlines_and_invalid_escapes_in_strings() {
        let raw = "{\"path\":\"s.py\",\"old_str\":\"\",\"new_str\":\"import re\nprint('it\\'s', re.sub('\\d', '', \\\"a1\\\"))\tx\"}";
        assert_eq!(
            parse_tool_arguments(raw),
            json!({
                "path": "s.py",
                "old_str": "",
                "new_str": "import re\nprint('it's', re.sub('\\d', '', \"a1\"))\tx"
            })
        );
    }

    #[test]
    fn unparseable_or_truncated_arguments_carry_the_parse_error() {
        for raw in [
            "{\"path\":\"s.py\",\"new_str\":\"partial",
            "{\"path\": s.py}",
        ] {
            let value = parse_tool_arguments(raw);
            let error = value[INVALID_ARGUMENTS_KEY].as_str().unwrap();
            assert!(error.contains("line 1"), "{error}");
            assert_eq!(value.as_object().unwrap().len(), 1);
        }
        assert_eq!(parse_tool_arguments("  "), json!({}));
    }

    #[test]
    fn string_escape_repair_can_be_disabled_for_ablation() {
        let raw = "{\"content\":\"first\nsecond\"}";
        assert_eq!(
            parse_tool_arguments_with_repair(raw, true),
            json!({"content": "first\nsecond"})
        );
        assert!(
            parse_tool_arguments_with_repair(raw, false)
                .get(INVALID_ARGUMENTS_KEY)
                .is_some()
        );
    }
}
