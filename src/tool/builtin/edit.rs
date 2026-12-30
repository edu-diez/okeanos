//! Built-in `edit` tool — modify files using diff/patch, whole-file, or str_replace format.
//!
//! Category: Write (requires approval).
//! Output is truncated to MAX_OUTPUT_BYTES.

use crate::events::ChangeKind;
use crate::tool::builtin::{MAX_OUTPUT_BYTES, fsio, truncate_output};
use crate::tool::diff::{FileChange, Snapshot};
use crate::tool::tool_trait::{Tool, ToolError, ToolExecutionResult, ToolSpec};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

/// Edit format for the edit tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditFormat {
    /// Unified diff/patch format (default for frontier models)
    #[default]
    Diff,
    /// Whole-file replacement format
    WholeFile,
    /// String replace format (find/replace)
    StrReplace,
}

impl EditFormat {
    /// Get the default edit format for a model tier.
    pub fn default_for_tier(tier: crate::model::ModelTier) -> Self {
        match tier {
            crate::model::ModelTier::Frontier => EditFormat::Diff,
            crate::model::ModelTier::Mid => EditFormat::Diff,
            crate::model::ModelTier::Small => EditFormat::StrReplace,
        }
    }
}

impl std::str::FromStr for EditFormat {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "diff" => Ok(EditFormat::Diff),
            "whole_file" => Ok(EditFormat::WholeFile),
            "str_replace" => Ok(EditFormat::StrReplace),
            _ => Err(format!("invalid edit format: {}", s)),
        }
    }
}

/// A single edit operation.
#[derive(Debug, Clone)]
enum EditOp {
    /// Unified diff/patch
    Diff(String),
    /// Whole file replacement
    WholeFile(String),
    /// String replace (old_str -> new_str)
    StrReplace { old_str: String, new_str: String },
}

/// Built-in tool for editing files.
#[derive(Debug, Default)]
pub struct EditTool {
    /// The edit format to use (can be overridden per invocation via args)
    default_format: EditFormat,
    /// Advertise only the fields of `default_format` (one format, no `oneOf`).
    simple_schema: bool,
    scope: Option<std::sync::Arc<crate::tool::workspace::WorkspaceScope>>,
}

impl EditTool {
    pub fn new() -> Self {
        Self {
            default_format: EditFormat::Diff,
            simple_schema: false,
            scope: None,
        }
    }

    /// Create an edit tool with a specific default format.
    pub fn with_format(format: EditFormat) -> Self {
        Self {
            default_format: format,
            simple_schema: false,
            scope: None,
        }
    }

    /// Advertise a minimal schema for `format` (for weaker models): only that format's
    /// fields, no `format` selector, no `oneOf`. Other formats are still accepted.
    pub fn simplified(mut self) -> Self {
        self.simple_schema = true;
        self
    }

    pub fn with_workspace_scope(
        mut self,
        scope: std::sync::Arc<crate::tool::workspace::WorkspaceScope>,
    ) -> Self {
        self.scope = Some(scope);
        self
    }

    pub(crate) fn workspace_scope(
        &self,
    ) -> Option<&std::sync::Arc<crate::tool::workspace::WorkspaceScope>> {
        self.scope.as_ref()
    }

    fn simple_spec(&self) -> ToolSpec {
        let (description, properties, required) = match self.default_format {
            EditFormat::StrReplace => (
                "Replace text in a file. `old_str` must match the file exactly, once. Empty \
                 `old_str` creates the file or appends `new_str` (write long files in parts).",
                serde_json::json!({
                    "path": {"type": "string", "description": "Path to the file."},
                    "old_str": {"type": "string", "description": "Exact text to replace."},
                    "new_str": {"type": "string", "description": "Replacement text."}
                }),
                serde_json::json!(["path", "old_str", "new_str"]),
            ),
            EditFormat::WholeFile => (
                "Overwrite a file with new content. `content` is the complete new file.",
                serde_json::json!({
                    "path": {"type": "string", "description": "Path to the file."},
                    "content": {"type": "string", "description": "Complete new file content."}
                }),
                serde_json::json!(["path", "content"]),
            ),
            EditFormat::Diff => (
                "Edit a file with a unified diff. `content` is the diff with @@ hunk headers.",
                serde_json::json!({
                    "path": {"type": "string", "description": "Path to the file."},
                    "content": {"type": "string", "description": "Unified diff."}
                }),
                serde_json::json!(["path", "content"]),
            ),
        };
        ToolSpec::new(
            "edit",
            description,
            serde_json::json!({
                "type": "object",
                "properties": properties,
                "required": required
            }),
        )
        .with_category(crate::tool::tool_trait::ToolCategory::Write)
    }
}

#[async_trait]
impl Tool for EditTool {
    fn spec(&self) -> ToolSpec {
        if self.simple_schema {
            return self.simple_spec();
        }
        ToolSpec::new(
            "edit",
            "Edit a file using diff/patch, whole-file replacement, or string replace.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Path to the file to edit."
                    },
                    "format": {
                        "type": "string",
                        "description": "Edit format. Defaults to model's preferred format.",
                        "enum": ["diff", "whole_file", "str_replace"]
                    },
                    "content": {
                        "type": "string",
                        "description": "For 'diff': unified diff/patch content. For 'whole_file': new file content."
                    },
                    "old_str": {
                        "type": "string",
                        "description": "For 'str_replace': text to replace. Empty creates the file or appends new_str (write long files in parts)."
                    },
                    "new_str": {
                        "type": "string",
                        "description": "For 'str_replace': the replacement text."
                    }
                },
                "required": ["path"],
                "oneOf": [
                    { "required": ["content"] },  // diff or whole_file
                    { "required": ["old_str", "new_str"] }  // str_replace
                ]
            }),
        )
        .with_category(crate::tool::tool_trait::ToolCategory::Write)
    }

    async fn execute(&self, args: Value) -> Result<ToolExecutionResult, ToolError> {
        let default_format = self.default_format;
        let scope = self.scope.clone();
        let plan =
            tokio::task::spawn_blocking(move || plan_edit(default_format, &args, scope.as_deref()))
                .await
                .map_err(|e| ToolError::ExecutionFailed(format!("read task failed: {e}")))??;
        let EditPlan {
            path,
            original,
            existed: _,
            new_content,
            text_format,
            fuzzy,
        } = plan;

        // Write the new content
        let bytes = text_format.restore(&new_content);
        let write_path = path.clone();
        let scope = self.scope.clone();
        tokio::task::spawn_blocking(move || {
            fsio::atomic_write_checked(&write_path, &bytes, &|real| match &scope {
                Some(scope) => scope.guard_write(real),
                None => crate::tool::workspace::guard_write(real),
            })?;
            fsio::record(&write_path, &bytes);
            Ok::<_, std::io::Error>(())
        })
        .await
        .map_err(|e| ToolError::ExecutionFailed(format!("write task failed: {e}")))?
        .map_err(|e| {
            ToolError::ExecutionFailed(format!("failed to write '{}': {e}", path.display()))
        })?;

        let mut output = format!(
            "Edited {} ({} -> {} bytes)",
            path.display(),
            original.len(),
            new_content.len()
        );
        if fuzzy {
            output.push_str("; old_str matched ignoring whitespace differences");
        }
        let (output, truncated) = truncate_output(&output, MAX_OUTPUT_BYTES);

        Ok(ToolExecutionResult {
            output,
            exit_code: None,
            timed_out: false,
            cancelled: false,
            truncated,
            images: Vec::new(),
        })
    }

    fn preview(&self, args: &Value) -> Option<FileChange> {
        let path = args.get("path").and_then(|v| v.as_str())?;
        Some(
            match plan_edit(self.default_format, args, self.scope.as_deref()) {
                Ok(plan) => {
                    let before = if plan.existed {
                        Snapshot::Text(plan.original)
                    } else {
                        Snapshot::Absent
                    };
                    FileChange::new(path, before, Snapshot::Text(plan.new_content))
                }
                Err(e) => FileChange::failed(path, ChangeKind::Modify, e.to_string()),
            },
        )
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn with_workspace_scope(
        &self,
        scope: std::sync::Arc<crate::tool::workspace::WorkspaceScope>,
    ) -> Option<std::sync::Arc<dyn Tool>> {
        let mut tool = Self::with_format(self.default_format);
        tool.simple_schema = self.simple_schema;
        tool.scope = Some(scope);
        Some(std::sync::Arc::new(tool))
    }
}

/// Everything an edit needs to run, computed without writing: shared by `execute` and `preview`
/// so the previewed content is exactly what gets written.
struct EditPlan {
    path: std::path::PathBuf,
    /// Content before the edit (empty when the file did not exist).
    original: String,
    existed: bool,
    /// Content after the edit, line endings normalised to `\n`.
    new_content: String,
    text_format: fsio::TextFormat,
    /// `old_str` only matched ignoring whitespace differences.
    fuzzy: bool,
}

/// Validate and apply an edit in memory (blocking: reads the file).
fn plan_edit(
    default_format: EditFormat,
    args: &Value,
    scope: Option<&crate::tool::workspace::WorkspaceScope>,
) -> Result<EditPlan, ToolError> {
    let path = args
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ToolError::InvalidArgs("missing required argument 'path'".into()))?;

    let path = scope.map_or_else(
        || std::path::PathBuf::from(path),
        |s| s.resolve_path(Path::new(path)),
    );
    match scope {
        Some(scope) => scope.guard_write(&path)?,
        None => crate::tool::workspace::guard_write(&path)?,
    }

    // Determine the edit format. Without an explicit `format`, the fields supplied decide
    // it, so `old_str`/`new_str` never fail for lack of `content`.
    let infer_str_replace = args.get("content").is_none()
        && args.get("old_str").is_some()
        && args.get("new_str").is_some();
    let format = args
        .get("format")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<EditFormat>().ok())
        .unwrap_or(if infer_str_replace {
            EditFormat::StrReplace
        } else {
            default_format
        });

    // Parse the edit operation based on format
    let op = match format {
        EditFormat::Diff => {
            let content = args
                .get("content")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    ToolError::InvalidArgs(
                        "missing required argument 'content' for diff format".into(),
                    )
                })?;
            EditOp::Diff(content.to_string())
        }
        EditFormat::WholeFile => {
            let content = args
                .get("content")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    ToolError::InvalidArgs(
                        "missing required argument 'content' for whole_file format".into(),
                    )
                })?;
            EditOp::WholeFile(content.to_string())
        }
        EditFormat::StrReplace => {
            let old_str = args
                .get("old_str")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    ToolError::InvalidArgs(
                        "missing required argument 'old_str' for str_replace format".into(),
                    )
                })?;
            let new_str = args
                .get("new_str")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    ToolError::InvalidArgs(
                        "missing required argument 'new_str' for str_replace format".into(),
                    )
                })?;
            EditOp::StrReplace {
                old_str: old_str.to_string(),
                new_str: new_str.to_string(),
            }
        }
    };

    // Read existing file content for diff/str_replace
    let (original, text_format, existed) = match fsio::read_existing(&path)? {
        Some(bytes) => {
            fsio::check_unchanged(&path, &bytes)?;
            let (text, text_format) = fsio::decode(&path, bytes)?;
            (text, text_format, true)
        }
        None => (String::new(), fsio::TextFormat::plain(), false),
    };

    // Apply the edit with preflight validation
    let mut fuzzy = false;
    let new_content = match &op {
        EditOp::Diff(patch) => apply_diff_with_validation(&original, patch)?,
        EditOp::WholeFile(content) => content.clone(),
        EditOp::StrReplace { old_str, new_str } if old_str.is_empty() => {
            append_text(&original, new_str)
        }
        EditOp::StrReplace { .. } if !existed => {
            return Err(ToolError::InvalidArgs(format!(
                "'{}' does not exist. To create it, call edit with an empty old_str and the \
                 file content as new_str.",
                path.display()
            )));
        }
        EditOp::StrReplace { old_str, new_str } => {
            let (content, used_fuzzy) = replace_forgiving(&original, old_str, new_str)?;
            fuzzy = used_fuzzy;
            content
        }
    };

    Ok(EditPlan {
        path,
        original,
        existed,
        new_content,
        text_format,
        fuzzy,
    })
}

/// Append `addition` to `original`, starting it on a new line when the file does not end with one.
fn append_text(original: &str, addition: &str) -> String {
    let mut out = String::with_capacity(original.len() + addition.len() + 1);
    out.push_str(original);
    if !original.is_empty() && !original.ends_with('\n') && !addition.starts_with('\n') {
        out.push('\n');
    }
    out.push_str(addition);
    out
}

/// Apply a unified diff/patch with preflight validation.
///
/// Validates that the patch can be applied cleanly before making any changes.
/// Returns the new content on success, or an error describing why the patch failed.
fn apply_diff_with_validation(original: &str, patch: &str) -> Result<String, ToolError> {
    // Parse the unified diff
    let diff = parse_unified_diff(patch)?;

    // Validate the diff can be applied (preflight)
    validate_diff(original, &diff)?;

    // Apply the diff
    apply_diff(original, &diff)
}

/// Parse a unified diff string into a list of hunks.
fn parse_unified_diff<'a>(patch: &'a str) -> Result<Vec<DiffHunk<'a>>, ToolError> {
    let lines: Vec<&str> = patch.lines().collect();
    let mut hunks = Vec::new();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];
        if line.starts_with("--- ") || line.starts_with("+++ ") {
            // Skip file headers
            i += 1;
            continue;
        }
        if line.starts_with("@@ ") {
            // Parse hunk header: @@ -old_start,old_count +new_start,new_count @@
            let hunk = parse_hunk_header(line)?;
            i += 1;

            // Collect hunk lines until next hunk or end
            let mut hunk_lines = Vec::new();
            while i < lines.len() && !lines[i].starts_with("@@ ") {
                hunk_lines.push(lines[i]);
                i += 1;
            }

            hunks.push(DiffHunk {
                old_start: hunk.0,
                old_count: hunk.1,
                new_start: hunk.2,
                _new_count: hunk.3,
                lines: hunk_lines,
            });
        } else {
            i += 1;
        }
    }

    if hunks.is_empty() {
        return Err(ToolError::InvalidArgs(
            "no valid hunks found in diff".into(),
        ));
    }

    Ok(hunks)
}

/// A single hunk in a unified diff.
#[derive(Debug, Clone)]
#[allow(dead_code)] // new_start is parsed but not used in current implementation
struct DiffHunk<'a> {
    old_start: usize,
    old_count: usize,
    new_start: usize,
    _new_count: usize,
    lines: Vec<&'a str>,
}

/// Parse a hunk header line like `@@ -1,5 +1,6 @@`.
fn parse_hunk_header(line: &str) -> Result<(usize, usize, usize, usize), ToolError> {
    // Format: @@ -old_start,old_count +new_start,new_count @@
    let line = line.trim();
    let Some(inner) = line
        .strip_prefix("@@")
        .and_then(|rest| rest.strip_suffix("@@"))
    else {
        return Err(ToolError::InvalidArgs(format!(
            "invalid hunk header: {line}"
        )));
    };

    let inner = inner.trim();
    let parts: Vec<&str> = inner.split_whitespace().collect();
    if parts.len() != 2 {
        return Err(ToolError::InvalidArgs(format!(
            "invalid hunk header format: {line}"
        )));
    }

    let parse_range = |s: &str| -> Result<(usize, usize), ToolError> {
        let s = s.trim_start_matches(['-', '+']);
        let parts: Vec<&str> = s.split(',').collect();
        let start = parts[0].parse::<usize>().map_err(|_| {
            ToolError::InvalidArgs(format!("invalid line number in hunk header: {s}"))
        })?;
        let count = if parts.len() > 1 {
            parts[1].parse::<usize>().map_err(|_| {
                ToolError::InvalidArgs(format!("invalid line count in hunk header: {s}"))
            })?
        } else {
            1
        };
        Ok((start, count))
    };

    let (old_start, old_count) = parse_range(parts[0])?;
    let (new_start, _new_count) = parse_range(parts[1])?;

    Ok((old_start, old_count, new_start, _new_count))
}

/// Validate that a diff can be applied to the original content.
fn validate_diff<'a>(original: &str, hunks: &[DiffHunk<'a>]) -> Result<(), ToolError> {
    let original_lines: Vec<&str> = original.lines().collect();
    let mut prev_end = 0;

    for hunk in hunks {
        // Check bounds (1-indexed in diff, 0-indexed in vec)
        let start = hunk.old_start.saturating_sub(1);
        if hunk.old_start == 0 && hunk.old_count > 0 {
            return Err(ToolError::InvalidArgs(
                "hunk starts at line 0 but removes or keeps existing lines".into(),
            ));
        }
        let end = start.checked_add(hunk.old_count).ok_or_else(|| {
            ToolError::InvalidArgs(format!("hunk line count {} is too large", hunk.old_count))
        })?;

        if start > original_lines.len() {
            return Err(ToolError::InvalidArgs(format!(
                "hunk starts at line {} but file has only {} lines",
                hunk.old_start,
                original_lines.len()
            )));
        }

        if end > original_lines.len() {
            return Err(ToolError::InvalidArgs(format!(
                "hunk spans to line {} but file has only {} lines",
                end,
                original_lines.len()
            )));
        }

        if start < prev_end {
            return Err(ToolError::InvalidArgs(format!(
                "hunk at line {} overlaps or precedes the previous hunk; \
                 hunks must be in order and must not overlap",
                hunk.old_start
            )));
        }
        prev_end = end;

        // Verify context lines match
        // Track original line index separately from hunk line index
        // because additions ('+') don't correspond to original lines
        let mut orig_idx = start;
        for line in &hunk.lines {
            if line.starts_with(' ') || line.starts_with('-') {
                if orig_idx >= original_lines.len() {
                    return Err(ToolError::InvalidArgs(format!(
                        "hunk context exceeds file length at line {}",
                        orig_idx + 1
                    )));
                }
                let expected = &line[1..]; // Strip leading ' ' or '-'
                if original_lines[orig_idx] != expected {
                    return Err(ToolError::InvalidArgs(format!(
                        "context mismatch at line {}: expected {:?}, got {:?}",
                        orig_idx + 1,
                        expected,
                        original_lines[orig_idx]
                    )));
                }
                orig_idx += 1;
            }
            // '+' lines are additions - don't increment orig_idx
        }

        let old_lines = hunk
            .lines
            .iter()
            .filter(|l| l.starts_with(' ') || l.starts_with('-'))
            .count();
        let new_lines = hunk
            .lines
            .iter()
            .filter(|l| l.starts_with(' ') || l.starts_with('+'))
            .count();
        if old_lines != hunk.old_count || new_lines != hunk._new_count {
            return Err(ToolError::InvalidArgs(format!(
                "hunk at line {} declares {} old and {} new lines but its body has \
                 {old_lines} old and {new_lines} new lines",
                hunk.old_start, hunk.old_count, hunk._new_count
            )));
        }
    }

    Ok(())
}

/// Apply a validated diff to the original content.
fn apply_diff<'a>(original: &str, hunks: &[DiffHunk<'a>]) -> Result<String, ToolError> {
    // Preserve whether original ended with newline
    let had_trailing_newline = original.ends_with('\n');

    let mut original_lines: Vec<String> = original.lines().map(|s| s.to_string()).collect();
    let mut line_offset: isize = 0; // Track line shifts from previous hunks

    for hunk in hunks {
        let start = isize::try_from(hunk.old_start.saturating_sub(1))
            .ok()
            .and_then(|s| s.checked_add(line_offset))
            .and_then(|s| usize::try_from(s).ok())
            .ok_or_else(|| {
                ToolError::ExecutionFailed(
                    "diff application failed: hunk bounds changed during application".into(),
                )
            })?;
        let old_count = hunk.old_count;

        // Build new lines from hunk
        let mut new_lines = Vec::new();
        for line in &hunk.lines {
            if let Some(stripped) = line.strip_prefix('+') {
                // Added line
                new_lines.push(stripped.to_string());
            } else if let Some(stripped) = line.strip_prefix(' ') {
                // Context line - keep as is
                new_lines.push(stripped.to_string());
            }
            // '-' lines are deletions - skip them
        }

        // Replace the old lines with new lines
        let end = start.saturating_add(old_count);
        if end > original_lines.len() {
            return Err(ToolError::ExecutionFailed(
                "diff application failed: hunk bounds changed during application".into(),
            ));
        }

        let inserted = new_lines.len();
        original_lines.splice(start..end, new_lines);

        // Update offset for subsequent hunks
        line_offset += inserted as isize - old_count as isize;
    }

    let mut result = original_lines.join("\n");
    if had_trailing_newline {
        result.push('\n');
    }
    Ok(result)
}

/// Apply string replace (find old_str, replace with new_str).
/// Replace `old_str` with `new_str`, tolerating whitespace differences.
///
/// 1. Exact unique match.
/// 2. Otherwise a unique line-wise match ignoring leading/trailing whitespace
///    (the replacement is re-indented to the file's indentation).
///
/// Returns the new content and whether the forgiving match was used. On failure the
/// error shows where the match is ambiguous or the closest region of the file.
fn replace_forgiving(
    original: &str,
    old_str: &str,
    new_str: &str,
) -> Result<(String, bool), ToolError> {
    if old_str.is_empty() {
        return Err(ToolError::InvalidArgs("old_str cannot be empty".into()));
    }

    let exact: Vec<usize> = original.match_indices(old_str).map(|(i, _)| i).collect();
    match exact.len() {
        1 => return Ok((original.replacen(old_str, new_str, 1), false)),
        n if n > 1 => {
            let lines: Vec<String> = exact
                .iter()
                .map(|&i| (original[..i].matches('\n').count() + 1).to_string())
                .collect();
            return Err(ToolError::InvalidArgs(format!(
                "old_str matches {n} times (at lines {}); replacement would be ambiguous. \
                 Include more surrounding lines in old_str to make it unique.",
                lines.join(", ")
            )));
        }
        _ => {}
    }

    let file_lines: Vec<&str> = original.split_inclusive('\n').collect();
    let old_lines: Vec<&str> = old_str.trim_matches('\n').lines().collect();
    let m = old_lines.len();
    if m == 0 || m > file_lines.len() {
        return Err(not_found_error(&file_lines, &old_lines));
    }

    let matches: Vec<usize> = (0..=file_lines.len() - m)
        .filter(|&s| (0..m).all(|k| file_lines[s + k].trim() == old_lines[k].trim()))
        .collect();
    match matches.len() {
        0 => Err(not_found_error(&file_lines, &old_lines)),
        1 => {
            let s = matches[0];
            let file_indent = leading_ws(file_lines[s]);
            let old_indent = leading_ws(old_lines[0]);
            let mut replacement = reindent(new_str.trim_matches('\n'), old_indent, file_indent);
            let last_had_newline = file_lines[s + m - 1].ends_with('\n');
            if !replacement.is_empty() && last_had_newline {
                replacement.push('\n');
            }
            let mut out = String::with_capacity(original.len() + replacement.len());
            out.extend(file_lines[..s].iter().copied());
            out.push_str(&replacement);
            out.extend(file_lines[s + m..].iter().copied());
            Ok((out, true))
        }
        n => {
            let at: Vec<String> = matches.iter().map(|s| (s + 1).to_string()).collect();
            Err(ToolError::InvalidArgs(format!(
                "old_str matches {n} places ignoring whitespace (starting at lines {}); \
                 replacement would be ambiguous. Include more surrounding lines.",
                at.join(", ")
            )))
        }
    }
}

fn leading_ws(line: &str) -> &str {
    &line[..line.len() - line.trim_start().len()]
}

/// Swap the `from` indentation prefix for `to` on every line that has it.
fn reindent(text: &str, from: &str, to: &str) -> String {
    if from == to {
        return text.to_string();
    }
    text.lines()
        .map(|l| match l.strip_prefix(from) {
            Some(rest) => format!("{to}{rest}"),
            None => l.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Error for a failed match, showing the file region most similar to `old_lines`.
fn not_found_error(file_lines: &[&str], old_lines: &[&str]) -> ToolError {
    let mut msg = String::from("old_str not found in file.");
    let m = old_lines.len();
    if m > 0 && m <= file_lines.len() {
        let mut best: Option<(f32, usize)> = None;
        for s in 0..=file_lines.len() - m {
            let score: f32 = (0..m)
                .map(|k| line_similarity(file_lines[s + k], old_lines[k]))
                .sum();
            if best.is_none_or(|(b, _)| score > b) {
                best = Some((score, s));
            }
        }
        if let Some((score, s)) = best
            && score / m as f32 >= 0.4
        {
            let end = (s + m).min(file_lines.len());
            msg.push_str(&format!(
                " Closest region in the file (lines {}-{}); copy old_str from it exactly:\n",
                s + 1,
                end
            ));
            for (i, l) in file_lines[s..end].iter().take(15).enumerate() {
                msg.push_str(&format!("{}: {}\n", s + i + 1, l.trim_end_matches('\n')));
            }
            return ToolError::InvalidArgs(msg.trim_end().to_string());
        }
    }
    msg.push_str(" Read the file again and copy the exact text you want to replace.");
    ToolError::InvalidArgs(msg)
}

/// Jaccard similarity of whitespace-separated tokens (1.0 when equal ignoring whitespace).
fn line_similarity(a: &str, b: &str) -> f32 {
    let (a, b) = (a.trim(), b.trim());
    if a == b {
        return 1.0;
    }
    let ta: std::collections::HashSet<&str> = a.split_whitespace().collect();
    let tb: std::collections::HashSet<&str> = b.split_whitespace().collect();
    let union = ta.union(&tb).count();
    if union == 0 {
        return 0.0;
    }
    ta.intersection(&tb).count() as f32 / union as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use tempfile::tempdir;

    /// The preview of every edit format equals the file after executing it.
    #[tokio::test]
    async fn preview_equals_the_file_after_every_edit_format() {
        let cases = [
            json!({"format": "str_replace", "old_str": "two", "new_str": "2\nextra"}),
            json!({"format": "whole_file", "content": "new\nbody\n"}),
            json!({
                "format": "diff",
                "content": "@@ -1,3 +1,3 @@\n one\n-two\n+TWO\n three\n"
            }),
        ];
        for (n, mut args) in cases.into_iter().enumerate() {
            let dir = tempdir().unwrap();
            let path = dir.path().join(format!("f{n}.txt"));
            // CRLF must not leak into the preview, and must survive the edit.
            fs::write(&path, "one\r\ntwo\r\nthree\r\n").unwrap();
            args["path"] = json!(path.to_str().unwrap());

            let tool = EditTool::new();
            let change = tool.preview(&args).expect("edit previews");
            assert!(change.error.is_none(), "{:?}", change.error);
            let Snapshot::Text(after) = change.after.clone() else {
                panic!("text expected");
            };
            assert_eq!(change.before, Snapshot::Text("one\ntwo\nthree\n".into()));
            assert_eq!(
                fs::read_to_string(&path).unwrap(),
                "one\r\ntwo\r\nthree\r\n"
            );

            tool.execute(args).await.unwrap();
            let (written, _) = fsio::decode(&path, fs::read(&path).unwrap()).expect("valid text");
            assert_eq!(written, after, "format #{n}");
        }
    }

    #[test]
    fn preview_of_a_failing_edit_is_an_error_not_a_blank_diff() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("a.txt");
        fs::write(&path, "alpha\n").unwrap();
        let args = json!({
            "path": path.to_str().unwrap(),
            "format": "str_replace",
            "old_str": "missing",
            "new_str": "x"
        });
        let diff = EditTool::new().preview(&args).unwrap().to_diff();
        assert!(!diff.error.as_deref().unwrap().is_empty());
        assert!(diff.unified.is_empty());
        assert_eq!(fs::read_to_string(&path).unwrap(), "alpha\n");
    }

    #[test]
    fn preview_of_a_new_file_is_a_create() {
        let dir = tempdir().unwrap();
        let args = json!({
            "path": dir.path().join("new.txt").to_str().unwrap(),
            "format": "whole_file",
            "content": "hello\n"
        });
        let diff = EditTool::new().preview(&args).unwrap().to_diff();
        assert_eq!(diff.change, ChangeKind::Create);
        assert_eq!(diff.added, 1);
        assert!(!dir.path().join("new.txt").exists());
    }

    #[tokio::test]
    async fn test_str_replace_preserves_crlf_and_bom() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("crlf.txt");
        fs::write(&p, "\u{feff}a\r\nb\r\nc\r\n").unwrap();
        EditTool::with_format(EditFormat::StrReplace)
            .execute(json!({"path": p.to_str().unwrap(), "old_str": "a\nb", "new_str": "a\nB"}))
            .await
            .unwrap();
        assert_eq!(fs::read(&p).unwrap(), "\u{feff}a\r\nB\r\nc\r\n".as_bytes());
    }

    #[tokio::test]
    async fn old_str_and_new_str_imply_str_replace_on_a_diff_default_tool() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("infer.txt");
        fs::write(&p, "a\nb\n").unwrap();
        EditTool::new()
            .execute(json!({"path": p.to_str().unwrap(), "old_str": "b", "new_str": "B"}))
            .await
            .unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap(), "a\nB\n");
    }

    #[tokio::test]
    async fn test_edit_refuses_non_utf8_and_stale_files() {
        let dir = tempdir().unwrap();
        let bin = dir.path().join("latin1.txt");
        fs::write(&bin, [b'a', 0xE9, b'\n']).unwrap();
        let tool = EditTool::with_format(EditFormat::StrReplace);
        let args = |p: &std::path::Path| json!({"path": p.to_str().unwrap(), "old_str": "a", "new_str": "b"});
        assert!(tool.execute(args(&bin)).await.is_err());

        let p = dir.path().join("stale.txt");
        fs::write(&p, "a\n").unwrap();
        fsio::record(&p, b"a\n");
        fs::write(&p, "a changed\n").unwrap();
        let err = tool.execute(args(&p)).await.unwrap_err().to_string();
        assert!(err.contains("changed since you last read"), "{err}");
    }

    #[tokio::test]
    async fn test_edit_tool_diff_basic() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        fs::write(&file_path, "line 1\nline 2\nline 3\n").unwrap();

        let tool = EditTool::with_format(EditFormat::Diff);
        let patch = r#"@@ -1,3 +1,4 @@
 line 1
 line 2
+new line
 line 3
"#;
        let result = tool
            .execute(json!({
                "path": file_path.to_str().unwrap(),
                "format": "diff",
                "content": patch
            }))
            .await
            .unwrap();

        assert!(!result.truncated);
        let content = fs::read_to_string(&file_path).unwrap();
        assert_eq!(content, "line 1\nline 2\nnew line\nline 3\n");
    }

    #[tokio::test]
    async fn test_edit_tool_diff_delete() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        fs::write(&file_path, "line 1\nline 2\nline 3\n").unwrap();

        let tool = EditTool::with_format(EditFormat::Diff);
        let patch = r#"@@ -1,3 +1,2 @@
 line 1
-line 2
 line 3
"#;
        let _result = tool
            .execute(json!({
                "path": file_path.to_str().unwrap(),
                "format": "diff",
                "content": patch
            }))
            .await
            .unwrap();

        let content = fs::read_to_string(&file_path).unwrap();
        assert_eq!(content, "line 1\nline 3\n");
    }

    #[tokio::test]
    async fn test_edit_tool_diff_replace() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        fs::write(&file_path, "line 1\nline 2\nline 3\n").unwrap();

        let tool = EditTool::with_format(EditFormat::Diff);
        let patch = r#"@@ -1,3 +1,3 @@
 line 1
-line 2
+replaced line
 line 3
"#;
        let _result = tool
            .execute(json!({
                "path": file_path.to_str().unwrap(),
                "format": "diff",
                "content": patch
            }))
            .await
            .unwrap();

        let content = fs::read_to_string(&file_path).unwrap();
        assert_eq!(content, "line 1\nreplaced line\nline 3\n");
    }

    #[tokio::test]
    async fn test_edit_tool_diff_invalid_context_fails() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        fs::write(&file_path, "line 1\nline 2\nline 3\n").unwrap();

        let tool = EditTool::with_format(EditFormat::Diff);
        // Wrong context - line 2 says "wrong" but file has "line 2"
        let patch = r#"@@ -1,3 +1,3 @@
 line 1
-wrong
 line 3
"#;
        let result = tool
            .execute(json!({
                "path": file_path.to_str().unwrap(),
                "format": "diff",
                "content": patch
            }))
            .await;

        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("context mismatch"));
    }

    #[tokio::test]
    async fn test_edit_tool_diff_out_of_bounds_fails() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        fs::write(&file_path, "line 1\nline 2\n").unwrap();

        let tool = EditTool::with_format(EditFormat::Diff);
        // Hunk references line 5 but file only has 2 lines
        let patch = r#"@@ -5,1 +5,1 @@
-line 5
+new line
"#;
        let result = tool
            .execute(json!({
                "path": file_path.to_str().unwrap(),
                "format": "diff",
                "content": patch
            }))
            .await;

        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("spans to line") || err.contains("starts at line"));
    }

    #[test]
    fn diff_body_must_match_declared_counts() {
        let err = apply_diff_with_validation("a\nb\nc\n", "@@ -1,3 +1,1 @@\n a\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("declares 3 old"), "{err}");
    }

    #[test]
    fn malformed_or_overlapping_hunks_are_errors_not_panics() {
        for patch in [
            "@@ @@\n a\n",
            "@@ \n a\n",
            "@@ -0,1 +0,1 @@\n a\n",
            format!("@@ -1,{} +1,1 @@\n a\n", usize::MAX).as_str(),
            "@@ -1,2 +1,2 @@\n a\n b\n@@ -2,1 +2,1 @@\n b\n",
        ] {
            assert!(
                apply_diff_with_validation("a\nb\nc\n", patch).is_err(),
                "{patch:?}"
            );
        }
    }

    #[tokio::test]
    async fn test_edit_tool_whole_file() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        fs::write(&file_path, "old content\n").unwrap();

        let tool = EditTool::with_format(EditFormat::WholeFile);
        let _result = tool
            .execute(json!({
                "path": file_path.to_str().unwrap(),
                "format": "whole_file",
                "content": "new content\n"
            }))
            .await
            .unwrap();

        let content = fs::read_to_string(&file_path).unwrap();
        assert_eq!(content, "new content\n");
    }

    #[tokio::test]
    async fn test_edit_tool_whole_file_create_new() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("new_file.txt");

        let tool = EditTool::with_format(EditFormat::WholeFile);
        let _result = tool
            .execute(json!({
                "path": file_path.to_str().unwrap(),
                "format": "whole_file",
                "content": "brand new file\n"
            }))
            .await
            .unwrap();

        let content = fs::read_to_string(&file_path).unwrap();
        assert_eq!(content, "brand new file\n");
    }

    #[tokio::test]
    async fn test_edit_tool_str_replace() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        fs::write(&file_path, "hello world\nhello universe\n").unwrap();

        let tool = EditTool::with_format(EditFormat::StrReplace);
        let _result = tool
            .execute(json!({
                "path": file_path.to_str().unwrap(),
                "format": "str_replace",
                "old_str": "hello world",
                "new_str": "hi world"
            }))
            .await
            .unwrap();

        let content = fs::read_to_string(&file_path).unwrap();
        assert_eq!(content, "hi world\nhello universe\n");
    }

    #[tokio::test]
    async fn test_edit_tool_str_replace_not_found_fails() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        fs::write(&file_path, "hello world\n").unwrap();

        let tool = EditTool::with_format(EditFormat::StrReplace);
        let result = tool
            .execute(json!({
                "path": file_path.to_str().unwrap(),
                "format": "str_replace",
                "old_str": "not in file",
                "new_str": "replacement"
            }))
            .await;

        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("not found"));
    }

    #[tokio::test]
    async fn test_edit_tool_str_replace_ambiguous_fails() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        fs::write(&file_path, "hello\nhello\nhello\n").unwrap();

        let tool = EditTool::with_format(EditFormat::StrReplace);
        let result = tool
            .execute(json!({
                "path": file_path.to_str().unwrap(),
                "format": "str_replace",
                "old_str": "hello",
                "new_str": "hi"
            }))
            .await;

        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("ambiguous"));
    }

    #[tokio::test]
    async fn empty_old_str_creates_then_appends_parts() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("game.py");
        let tool = EditTool::with_format(EditFormat::StrReplace).simplified();
        let part = |text: &str| json!({"path": file_path.to_str().unwrap(), "old_str": "", "new_str": text});

        let preview = tool.preview(&part("import curses")).unwrap();
        assert_eq!(preview.kind, ChangeKind::Create);
        tool.execute(part("import curses")).await.unwrap();
        tool.execute(part("def main():\n    pass\n")).await.unwrap();
        tool.execute(part("main()\n")).await.unwrap();
        assert_eq!(
            fs::read_to_string(&file_path).unwrap(),
            "import curses\ndef main():\n    pass\nmain()\n"
        );

        let missing = dir.path().join("missing.py");
        let err = tool
            .execute(json!({"path": missing.to_str().unwrap(), "old_str": "x", "new_str": "y"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("does not exist") && err.contains("empty old_str"),
            "{err}"
        );
        assert!(!missing.exists());
    }

    #[tokio::test]
    async fn test_edit_tool_missing_args() {
        let tool = EditTool::new();
        let result = tool.execute(json!({})).await;
        assert!(result.is_err());

        let result = tool.execute(json!({"path": "/tmp/x"})).await;
        assert!(result.is_err()); // Missing content/old_str+new_str

        let result = tool
            .execute(json!({"path": "/tmp/x", "format": "diff"}))
            .await;
        assert!(result.is_err()); // Missing content for diff
    }

    #[tokio::test]
    async fn test_edit_tool_diff_multiple_hunks() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        fs::write(&file_path, "line 1\nline 2\nline 3\nline 4\nline 5\n").unwrap();

        let tool = EditTool::with_format(EditFormat::Diff);
        let patch = r#"@@ -1,2 +1,3 @@
 line 1
+new at top
 line 2
@@ -4,2 +5,2 @@
 line 4
-line 5
+replaced 5
"#;
        let _result = tool
            .execute(json!({
                "path": file_path.to_str().unwrap(),
                "format": "diff",
                "content": patch
            }))
            .await
            .unwrap();

        let content = fs::read_to_string(&file_path).unwrap();
        assert_eq!(
            content,
            "line 1\nnew at top\nline 2\nline 3\nline 4\nreplaced 5\n"
        );
    }

    #[tokio::test]
    async fn test_edit_format_default_for_tier() {
        assert_eq!(
            EditFormat::default_for_tier(crate::model::ModelTier::Frontier),
            EditFormat::Diff
        );
        assert_eq!(
            EditFormat::default_for_tier(crate::model::ModelTier::Mid),
            EditFormat::Diff
        );
        assert_eq!(
            EditFormat::default_for_tier(crate::model::ModelTier::Small),
            EditFormat::StrReplace
        );
    }

    #[test]
    fn str_replace_matches_ignoring_whitespace_and_reindents() {
        let file = "fn a() {\n    let x = 1;\n    let y = 2;\n}\n";
        // Model dropped the indentation and added trailing spaces.
        let (out, fuzzy) =
            replace_forgiving(file, "let x = 1;  \nlet y = 2;", "let x = 10;\nlet y = 20;")
                .unwrap();
        assert!(fuzzy);
        assert_eq!(out, "fn a() {\n    let x = 10;\n    let y = 20;\n}\n");
    }

    #[test]
    fn str_replace_ambiguous_lists_lines() {
        let err = replace_forgiving("a\nb\na\n", "a", "c")
            .unwrap_err()
            .to_string();
        assert!(err.contains("lines 1, 3"), "{err}");
        let err = replace_forgiving("  a\nb\n a\n", "a ", "c")
            .unwrap_err()
            .to_string();
        assert!(err.contains("ambiguous"), "{err}");
    }

    #[test]
    fn str_replace_not_found_shows_closest_region() {
        let file = "one\nfn compute(total: u32) -> u32 {\n    total + 1\n}\n";
        let err = replace_forgiving(file, "fn compute(count: u32) -> u32 {", "x")
            .unwrap_err()
            .to_string();
        assert!(err.contains("Closest region"), "{err}");
        assert!(err.contains("2: fn compute(total: u32)"), "{err}");
        let err = replace_forgiving(file, "zzz qqq", "x")
            .unwrap_err()
            .to_string();
        assert!(!err.contains("Closest region"), "{err}");
    }

    #[test]
    fn simplified_schema_has_one_format_and_no_one_of() {
        let spec = EditTool::with_format(EditFormat::StrReplace)
            .simplified()
            .spec();
        let props = spec.input_schema["properties"].as_object().unwrap();
        assert!(props.contains_key("old_str") && !props.contains_key("format"));
        assert!(spec.input_schema.get("oneOf").is_none());
    }

    #[tokio::test]
    async fn test_edit_format_from_str() {
        assert_eq!("diff".parse::<EditFormat>(), Ok(EditFormat::Diff));
        assert_eq!(
            "whole_file".parse::<EditFormat>(),
            Ok(EditFormat::WholeFile)
        );
        assert_eq!(
            "str_replace".parse::<EditFormat>(),
            Ok(EditFormat::StrReplace)
        );
        assert!("invalid".parse::<EditFormat>().is_err());
    }
}
