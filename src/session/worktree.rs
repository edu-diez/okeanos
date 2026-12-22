//! Persistent, isolated Git worktrees for interactive session tabs.

use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, thiserror::Error)]
pub enum WorktreeError {
    #[error("failed to {operation} Git worktree at {path}: {source}")]
    Io {
        operation: &'static str,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("not a Git working tree: {0}")]
    NotGitRepository(PathBuf),
    #[error(
        "the source checkout has uncommitted changes; choose shared workspace or confirm starting from HEAD"
    )]
    DirtySource,
    #[error("worktree {0} has uncommitted or ignored files; it must be preserved")]
    DirtyWorktree(PathBuf),
    #[error("Git {operation} failed: {stderr}")]
    Git {
        operation: &'static str,
        stderr: String,
    },
    #[error("invalid session id for worktree: {0}")]
    InvalidSessionId(String),
}

/// A persistent worktree owned by an interactive session.
///
/// Dropping this value never removes files or branches. Explicit cleanup refuses dirty
/// worktrees, including those containing ignored files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionWorktree {
    git_root: PathBuf,
    path: PathBuf,
    branch: String,
}

impl SessionWorktree {
    /// Create a branch and worktree at `HEAD`. Dirty source changes are rejected unless the
    /// caller has explicitly warned the user that uncommitted changes are not copied.
    pub fn create(
        project_root: &Path,
        worktree_root: &Path,
        session_id: &str,
        allow_dirty_source: bool,
    ) -> Result<Self, WorktreeError> {
        if !valid_session_id(session_id) {
            return Err(WorktreeError::InvalidSessionId(session_id.to_string()));
        }
        let git_root = git_output(
            project_root,
            &["rev-parse", "--show-toplevel"],
            "find Git repository",
        )?
        .trim()
        .to_string();
        let git_root = PathBuf::from(git_root);
        let git_root = std::fs::canonicalize(&git_root).map_err(|source| WorktreeError::Io {
            operation: "resolve Git repository",
            path: git_root.clone(),
            source,
        })?;

        if !allow_dirty_source && Self::source_is_dirty(&git_root)? {
            return Err(WorktreeError::DirtySource);
        }

        let branch = format!("okeanos/session/{session_id}");
        let path = worktree_root.join(session_id);
        std::fs::create_dir_all(worktree_root).map_err(|source| WorktreeError::Io {
            operation: "create worktree storage",
            path: worktree_root.to_path_buf(),
            source,
        })?;
        if path.exists() {
            return Err(WorktreeError::Git {
                operation: "create",
                stderr: format!("worktree path already exists: {}", path.display()),
            });
        }

        let output = Command::new("git")
            .args(["worktree", "add", "-b", &branch])
            .arg(&path)
            .arg("HEAD")
            .current_dir(&git_root)
            .output()
            .map_err(|source| WorktreeError::Io {
                operation: "create",
                path: path.clone(),
                source,
            })?;
        if !output.status.success() {
            return Err(WorktreeError::Git {
                operation: "create",
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }

        Ok(Self {
            git_root,
            path,
            branch,
        })
    }

    pub fn git_root(&self) -> &Path {
        &self.git_root
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn branch(&self) -> &str {
        &self.branch
    }

    pub fn source_is_dirty(project_root: &Path) -> Result<bool, WorktreeError> {
        let output = git_output(
            project_root,
            &["status", "--porcelain", "--untracked-files=all"],
            "inspect source checkout",
        )?;
        Ok(!output.trim().is_empty())
    }

    /// Remove a clean worktree, keeping its branch and refusing ignored or untracked files.
    pub fn cleanup(self) -> Result<(), WorktreeError> {
        let status = git_output(
            &self.path,
            &[
                "status",
                "--porcelain",
                "--untracked-files=all",
                "--ignored",
            ],
            "inspect worktree",
        )?;
        if !status.trim().is_empty() {
            return Err(WorktreeError::DirtyWorktree(self.path));
        }
        let mut command = Command::new("git");
        command.args(["worktree", "remove"]);
        let output = command
            .arg(&self.path)
            .current_dir(&self.git_root)
            .output()
            .map_err(|source| WorktreeError::Io {
                operation: "remove",
                path: self.path.clone(),
                source,
            })?;
        if !output.status.success() {
            return Err(WorktreeError::Git {
                operation: "remove",
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }

        Ok(())
    }
}

fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn git_output(cwd: &Path, args: &[&str], operation: &'static str) -> Result<String, WorktreeError> {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .map_err(|source| WorktreeError::Io {
            operation,
            path: cwd.to_path_buf(),
            source,
        })?;
    if !output.status.success() {
        return Err(WorktreeError::Git {
            operation,
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repository(root: &Path) {
        let run = |args: &[&str]| {
            let output = Command::new("git")
                .args(args)
                .current_dir(root)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        std::fs::create_dir_all(root).unwrap();
        run(&["init"]);
        run(&["config", "user.name", "test"]);
        run(&["config", "user.email", "test@example.invalid"]);
        run(&["config", "core.autocrlf", "false"]);
        std::fs::write(root.join("tracked.txt"), "base\n").unwrap();
        run(&["add", "tracked.txt"]);
        run(&["commit", "-m", "initial"]);
    }

    #[test]
    fn dirty_source_requires_confirmation_and_worktree_starts_at_head() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        let worktrees = temp.path().join("worktrees");
        repository(&repo);
        std::fs::write(repo.join("tracked.txt"), "uncommitted\n").unwrap();

        assert!(matches!(
            SessionWorktree::create(&repo, &worktrees, "session-1", false),
            Err(WorktreeError::DirtySource)
        ));
        let worktree = SessionWorktree::create(&repo, &worktrees, "session-1", true).unwrap();
        assert_eq!(
            std::fs::read_to_string(worktree.path().join("tracked.txt")).unwrap(),
            "base\n"
        );
        assert_eq!(worktree.branch(), "okeanos/session/session-1");
    }

    #[test]
    fn dirty_worktree_is_never_removed_without_confirmation() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        let worktrees = temp.path().join("worktrees");
        repository(&repo);
        let worktree = SessionWorktree::create(&repo, &worktrees, "session-2", false).unwrap();
        std::fs::write(worktree.path().join("new.txt"), "keep me\n").unwrap();

        let error = worktree.clone().cleanup().unwrap_err();
        assert!(matches!(error, WorktreeError::DirtyWorktree(_)));
        assert!(worktree.path().exists());
        std::fs::remove_file(worktree.path().join("new.txt")).unwrap();
        worktree.cleanup().unwrap();
        assert!(!worktrees.join("session-2").exists());
    }

    #[test]
    fn cleanup_preserves_ignored_files() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        repository(&repo);
        let worktree =
            SessionWorktree::create(&repo, &temp.path().join("worktrees"), "session-3", false)
                .unwrap();
        std::fs::write(worktree.path().join(".gitignore"), "private.txt\n").unwrap();
        std::fs::write(worktree.path().join("private.txt"), "keep\n").unwrap();
        let output = Command::new("git")
            .args(["add", ".gitignore"])
            .current_dir(worktree.path())
            .output()
            .unwrap();
        assert!(output.status.success());
        let output = Command::new("git")
            .args(["commit", "-m", "ignore"])
            .current_dir(worktree.path())
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(matches!(
            worktree.clone().cleanup(),
            Err(WorktreeError::DirtyWorktree(_))
        ));
        assert!(worktree.path().join("private.txt").exists());
    }

    #[test]
    fn session_id_cannot_escape_worktree_storage() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        repository(&repo);

        assert!(matches!(
            SessionWorktree::create(&repo, temp.path(), "../outside", true),
            Err(WorktreeError::InvalidSessionId(_))
        ));
    }
}
