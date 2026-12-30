//! Built-in `write` tool — create or overwrite a file.
//!
//! Category: Write (requires approval).
//! Output is truncated to MAX_OUTPUT_BYTES.

use crate::events::ChangeKind;
use crate::tool::builtin::{MAX_OUTPUT_BYTES, fsio, truncate_output};
use crate::tool::diff::{FileChange, Snapshot};
use crate::tool::tool_trait::{Tool, ToolError, ToolExecutionResult, ToolSpec};
use async_trait::async_trait;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Built-in tool for writing file contents.
#[derive(Debug, Default)]
pub struct WriteTool {
    scope: Option<std::sync::Arc<crate::tool::workspace::WorkspaceScope>>,
}

impl WriteTool {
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
impl Tool for WriteTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "write",
            "Create or overwrite a file at the given path.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Path to the file to write."
                    },
                    "content": {
                        "type": "string",
                        "description": "Content to write to the file."
                    }
                },
                "required": ["path", "content"]
            }),
        )
        .with_category(crate::tool::tool_trait::ToolCategory::Write)
    }

    async fn execute(&self, args: Value) -> Result<ToolExecutionResult, ToolError> {
        let scope = self.scope.clone();
        let plan = tokio::task::spawn_blocking(move || plan_write(&args, scope.as_deref()))
            .await
            .map_err(|e| ToolError::ExecutionFailed(format!("write task failed: {e}")))??;
        let WritePlan {
            path,
            content,
            before: _,
        } = plan;

        let write_path = path.clone();
        let bytes = content.as_bytes().to_vec();
        let scope = self.scope.clone();
        tokio::task::spawn_blocking(move || {
            fsio::atomic_write_checked(&write_path, &bytes, &|real| match &scope {
                Some(scope) => scope.guard_write(real),
                None => crate::tool::workspace::guard_write(real),
            })
            .map_err(|e| {
                ToolError::ExecutionFailed(format!(
                    "failed to write '{}': {e}",
                    write_path.display()
                ))
            })?;
            fsio::record(&write_path, &bytes);
            Ok::<_, ToolError>(())
        })
        .await
        .map_err(|e| ToolError::ExecutionFailed(format!("write task failed: {e}")))??;

        let output = format!("Wrote {} bytes to {}", content.len(), path.display());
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
        Some(match plan_write(args, self.scope.as_deref()) {
            Ok(plan) => FileChange::new(path, plan.before, Snapshot::Text(plan.content)),
            Err(e) => FileChange::failed(path, ChangeKind::Create, e.to_string()),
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

/// Validated `write` call: shared by `execute` and `preview`.
struct WritePlan {
    path: PathBuf,
    content: String,
    /// What the file holds now.
    before: Snapshot,
}

/// Check a `write` call against the workspace roots and the stale-read guard (blocking).
fn plan_write(
    args: &Value,
    scope: Option<&crate::tool::workspace::WorkspaceScope>,
) -> Result<WritePlan, ToolError> {
    let path = args
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ToolError::InvalidArgs("missing required argument 'path'".into()))?;
    let content = args
        .get("content")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ToolError::InvalidArgs("missing required argument 'content'".into()))?;

    let path = scope.map_or_else(|| PathBuf::from(path), |s| s.resolve_path(Path::new(path)));
    match scope {
        Some(scope) => scope.guard_write(&path)?,
        None => crate::tool::workspace::guard_write(&path)?,
    }
    let before = match fsio::read_existing(&path)? {
        Some(existing) => {
            fsio::check_unchanged(&path, &existing)?;
            match String::from_utf8(existing) {
                Ok(text) => Snapshot::Text(text),
                Err(e) => Snapshot::Opaque(format!(
                    "binary or non-UTF-8 content ({} bytes) will be replaced",
                    e.as_bytes().len()
                )),
            }
        }
        None => Snapshot::Absent,
    };
    Ok(WritePlan {
        path,
        content: content.to_string(),
        before,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_write_tool_basic() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("test.txt");

        let tool = WriteTool::new();
        let result = tool
            .execute(json!({
                "path": file_path.to_str().unwrap(),
                "content": "Hello, World!"
            }))
            .await
            .unwrap();

        assert!(!result.truncated);
        assert!(result.output.contains("Wrote"));

        let content = fs::read_to_string(&file_path).unwrap();
        assert_eq!(content, "Hello, World!");
    }

    #[tokio::test]
    async fn test_write_tool_creates_parent_dirs() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("subdir").join("nested").join("test.txt");

        let tool = WriteTool::new();
        let result = tool
            .execute(json!({
                "path": file_path.to_str().unwrap(),
                "content": "nested content"
            }))
            .await
            .unwrap();

        assert!(!result.truncated);
        let content = fs::read_to_string(&file_path).unwrap();
        assert_eq!(content, "nested content");
    }

    #[tokio::test]
    async fn test_write_tool_overwrites() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        fs::write(&file_path, "old content").unwrap();

        let tool = WriteTool::new();
        let result = tool
            .execute(json!({
                "path": file_path.to_str().unwrap(),
                "content": "new content"
            }))
            .await
            .unwrap();

        assert!(!result.truncated);
        let content = fs::read_to_string(&file_path).unwrap();
        assert_eq!(content, "new content");
    }

    #[tokio::test]
    async fn preview_equals_the_file_after_writing() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("w.txt");
        fs::write(&path, "old\nline\n").unwrap();
        let args = json!({"path": path.to_str().unwrap(), "content": "new\nline\n"});

        let tool = WriteTool::new();
        let change = tool.preview(&args).unwrap();
        assert_eq!(change.kind, ChangeKind::Modify);
        assert_eq!(change.before, Snapshot::Text("old\nline\n".into()));
        assert_eq!(fs::read_to_string(&path).unwrap(), "old\nline\n");

        tool.execute(args).await.unwrap();
        assert_eq!(
            change.after,
            Snapshot::Text(fs::read_to_string(&path).unwrap())
        );
    }

    #[test]
    fn preview_of_overwriting_binary_names_the_size() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("b.bin");
        fs::write(&path, [0xff, 0xfe, 0x00, 0x01]).unwrap();
        let args = json!({"path": path.to_str().unwrap(), "content": "text"});
        let diff = WriteTool::new().preview(&args).unwrap().to_diff();
        assert!(diff.unified.is_empty());
        assert!(diff.note.unwrap().contains("4 bytes"));
    }

    #[tokio::test]
    async fn test_write_tool_missing_args() {
        let tool = WriteTool::new();
        let result = tool.execute(json!({"path": "/tmp/x"})).await;
        assert!(result.is_err());

        let result = tool.execute(json!({"content": "hello"})).await;
        assert!(result.is_err());
    }
}
