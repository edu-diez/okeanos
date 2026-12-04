//! Built-in `delete` tool — delete a file or directory.
//!
//! Category: Delete (requires approval).

use crate::events::ChangeKind;
use crate::tool::builtin::{MAX_OUTPUT_BYTES, fsio, truncate_output};
use crate::tool::diff::{FileChange, Snapshot};
use crate::tool::tool_trait::{Tool, ToolError, ToolExecutionResult, ToolSpec};
use async_trait::async_trait;
use serde_json::Value;
use std::path::Path;

/// Built-in tool for deleting files or directories.
#[derive(Debug, Default)]
pub struct DeleteTool {
    scope: Option<std::sync::Arc<crate::tool::workspace::WorkspaceScope>>,
}

impl DeleteTool {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_workspace_scope(
        mut self,
        scope: std::sync::Arc<crate::tool::workspace::WorkspaceScope>,
    ) -> Self {
        self.scope = Some(scope);
        self
    }
}

#[async_trait]
impl Tool for DeleteTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "delete",
            "Delete a file or directory.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Path to the file or directory to delete."
                    }
                },
                "required": ["path"]
            }),
        )
        .with_category(crate::tool::tool_trait::ToolCategory::Delete)
    }

    async fn execute(&self, args: Value) -> Result<ToolExecutionResult, ToolError> {
        let path = args
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidArgs("missing required argument 'path'".into()))?;

        let path = self.scope.as_ref().map_or_else(
            || std::path::PathBuf::from(path),
            |s| s.resolve_path(Path::new(path)),
        );
        match &self.scope {
            Some(scope) => scope.guard_write(&path)?,
            None => crate::tool::workspace::guard_write(&path)?,
        }

        if path.is_dir() {
            std::fs::remove_dir_all(&path).map_err(|e| {
                ToolError::ExecutionFailed(format!(
                    "failed to delete directory '{}': {e}",
                    path.display()
                ))
            })?;
        } else {
            std::fs::remove_file(&path).map_err(|e| {
                ToolError::ExecutionFailed(format!(
                    "failed to delete file '{}': {e}",
                    path.display()
                ))
            })?;
        }

        let output = format!("Deleted {}", path.display());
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
        let raw = args.get("path").and_then(|v| v.as_str())?;
        let path = self.scope.as_ref().map_or_else(
            || std::path::PathBuf::from(raw),
            |s| s.resolve_path(Path::new(raw)),
        );
        Some(match plan_delete(&path, self.scope.as_deref()) {
            Ok(before) => FileChange::new(raw, before, Snapshot::Absent),
            Err(e) => FileChange::failed(raw, ChangeKind::Delete, e.to_string()),
        })
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn with_workspace_scope(
        &self,
        scope: std::sync::Arc<crate::tool::workspace::WorkspaceScope>,
    ) -> Option<std::sync::Arc<dyn Tool>> {
        Some(std::sync::Arc::new(Self::new().with_workspace_scope(scope)))
    }
}

/// Directory entries visited when sizing a directory for the preview.
const MAX_DIR_ENTRIES: usize = 10_000;

/// What deleting `path` removes: the text of a file, or a size for directories and files that
/// cannot be shown as a diff. Fails like `execute` would when the path cannot be deleted.
fn plan_delete(
    path: &Path,
    scope: Option<&crate::tool::workspace::WorkspaceScope>,
) -> Result<Snapshot, ToolError> {
    match scope {
        Some(scope) => scope.guard_write(path)?,
        None => crate::tool::workspace::guard_write(path)?,
    }
    let meta = std::fs::symlink_metadata(path).map_err(|e| {
        ToolError::ExecutionFailed(format!("cannot delete '{}': {e}", path.display()))
    })?;
    if meta.is_dir() {
        let (files, bytes, complete) = dir_size(path);
        let more = if complete { "" } else { "+" };
        return Ok(Snapshot::Opaque(format!(
            "directory with {files}{more} files ({bytes}{more} bytes) will be removed"
        )));
    }
    if meta.len() > fsio::MAX_FILE_BYTES {
        return Ok(Snapshot::Opaque(format!(
            "file of {} bytes will be removed (too large to preview)",
            meta.len()
        )));
    }
    match std::fs::read(path) {
        Ok(bytes) => Ok(match String::from_utf8(bytes) {
            Ok(text) => Snapshot::Text(text),
            Err(e) => Snapshot::Opaque(format!(
                "binary or non-UTF-8 file of {} bytes will be removed",
                e.as_bytes().len()
            )),
        }),
        // Symlinks to nowhere and unreadable files can still be deleted.
        Err(_) => Ok(Snapshot::Opaque(format!(
            "{} bytes will be removed (content not readable)",
            meta.len()
        ))),
    }
}

/// Count files and bytes under `dir`, stopping after [`MAX_DIR_ENTRIES`] entries
/// (the flag is false when it stopped early).
fn dir_size(dir: &Path) -> (usize, u64, bool) {
    let (mut files, mut bytes, mut seen) = (0usize, 0u64, 0usize);
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > MAX_DIR_ENTRIES {
                return (files, bytes, false);
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                files += 1;
                bytes += meta.len();
            }
        }
    }
    (files, bytes, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_delete_tool_file() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        fs::write(&file_path, "to be deleted").unwrap();

        let tool = DeleteTool::new();
        let result = tool
            .execute(json!({"path": file_path.to_str().unwrap()}))
            .await
            .unwrap();

        assert!(!result.truncated);
        assert!(!file_path.exists());
    }

    #[tokio::test]
    async fn test_delete_tool_directory() {
        let dir = tempdir().unwrap();
        let subdir = dir.path().join("subdir");
        fs::create_dir_all(&subdir).unwrap();
        fs::write(subdir.join("file.txt"), "content").unwrap();

        let tool = DeleteTool::new();
        let result = tool
            .execute(json!({"path": subdir.to_str().unwrap()}))
            .await
            .unwrap();

        assert!(!result.truncated);
        assert!(!subdir.exists());
    }

    #[tokio::test]
    async fn test_delete_tool_nonexistent() {
        let tool = DeleteTool::new();
        let result = tool
            .execute(json!({"path": "/tmp/okeanos-nonexistent-12345"}))
            .await;

        assert!(result.is_err());
    }

    #[test]
    fn preview_shows_removed_text_and_sizes_for_directories() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("f.txt");
        fs::write(&file, "a\nb\n").unwrap();
        let diff = DeleteTool::new()
            .preview(&json!({"path": file.to_str().unwrap()}))
            .unwrap()
            .to_diff();
        assert_eq!(diff.change, ChangeKind::Delete);
        assert_eq!((diff.added, diff.removed), (0, 2));
        assert!(file.exists(), "preview must not delete");

        let sub = dir.path().join("sub");
        fs::create_dir_all(sub.join("inner")).unwrap();
        fs::write(sub.join("x"), "123").unwrap();
        fs::write(sub.join("inner").join("y"), "45").unwrap();
        let diff = DeleteTool::new()
            .preview(&json!({"path": sub.to_str().unwrap()}))
            .unwrap()
            .to_diff();
        assert!(diff.unified.is_empty());
        assert!(diff.note.unwrap().contains("2 files (5 bytes)"));
        assert!(sub.exists());
    }

    #[test]
    fn preview_of_a_missing_path_is_an_error() {
        let diff = DeleteTool::new()
            .preview(&json!({"path": "/tmp/okeanos-nonexistent-12345"}))
            .unwrap()
            .to_diff();
        assert!(diff.error.is_some());
    }

    #[tokio::test]
    async fn test_delete_tool_missing_path_arg() {
        let tool = DeleteTool::new();
        let result = tool.execute(json!({})).await;
        assert!(result.is_err());
    }
}
