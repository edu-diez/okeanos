//! Shared validation and path matching for stop-time checks.

use regex::Regex;

pub(crate) fn glob_regex(pattern: &str) -> Result<Regex, String> {
    let mut regex = String::from("^");
    let mut chars = pattern.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '*' if chars.peek() == Some(&'*') => {
                chars.next();
                if chars.peek() == Some(&'/') {
                    chars.next();
                    regex.push_str("(?:.*/)?");
                } else {
                    regex.push_str(".*");
                }
            }
            '*' => regex.push_str("[^/]*"),
            '?' => regex.push_str("[^/]"),
            '\\' => regex.push('/'),
            ch => regex.push_str(&regex::escape(&ch.to_string())),
        }
    }
    regex.push('$');
    Regex::new(&regex).map_err(|e| format!("invalid file glob '{pattern}': {e}"))
}

pub(crate) fn validate(config: &crate::config::CheckSection, index: usize) -> Result<(), String> {
    if config.name.trim().is_empty() {
        return Err(format!("checks[{index}].name must not be empty"));
    }
    if config.command.trim().is_empty() {
        return Err(format!("checks[{index}].command must not be empty"));
    }
    if let Some(timeout) = config.timeout_secs
        && !(1..=3600).contains(&timeout)
    {
        return Err(format!(
            "checks[{index}].timeout_secs must be between 1 and 3600, got {timeout}"
        ));
    }
    for glob in &config.files {
        if glob.trim().is_empty() {
            return Err(format!(
                "checks[{index}].files must not contain empty globs"
            ));
        }
        glob_regex(glob)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_globs_support_root_and_nested_paths() {
        let nested = glob_regex("src/**/*.rs").unwrap();
        assert!(nested.is_match("src/lib.rs"));
        assert!(nested.is_match("src/nested/lib.rs"));
        assert!(!nested.is_match("tests/lib.rs"));

        let one_level = glob_regex("src/*.rs").unwrap();
        assert!(one_level.is_match("src/lib.rs"));
        assert!(!one_level.is_match("src/nested/lib.rs"));
    }

    #[test]
    fn config_rejects_bad_check_values_and_globs() {
        let valid = crate::config::CheckSection {
            name: "typecheck".into(),
            command: "cargo check".into(),
            files: vec!["src/**/*.rs".into()],
            timeout_secs: Some(60),
        };
        crate::config::Config {
            checks: vec![valid.clone()],
            ..Default::default()
        }
        .validate()
        .unwrap();

        for check in [
            crate::config::CheckSection {
                name: String::new(),
                ..valid.clone()
            },
            crate::config::CheckSection {
                timeout_secs: Some(3601),
                ..valid.clone()
            },
            crate::config::CheckSection {
                files: vec![String::new()],
                ..valid
            },
        ] {
            assert!(
                crate::config::Config {
                    checks: vec![check],
                    ..Default::default()
                }
                .validate()
                .is_err()
            );
        }
    }
}
