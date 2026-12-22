//! The project label in the composer's top border: folder name and git branch
//! (tui-design.md §5.9). The branch is read from `.git/HEAD` as a plain file, never by
//! starting `git`, because it is polled while the TUI runs.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How often the branch is re-read, so a checkout during the session shows up.
const REFRESH: Duration = Duration::from_secs(2);

/// Folder name and current branch of the working directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectInfo {
    pub name: String,
    /// Branch name, the short commit id when HEAD is detached, `None` outside a repository.
    pub branch: Option<String>,
}

impl ProjectInfo {
    pub fn read(dir: &Path) -> Self {
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| dir.display().to_string());
        Self {
            name,
            branch: read_branch(dir),
        }
    }
}

/// Re-reads the project label at most every [`REFRESH`].
#[derive(Debug)]
pub struct ProjectWatcher {
    dir: PathBuf,
    name: Option<String>,
    info: ProjectInfo,
    read_at: Instant,
}

impl ProjectWatcher {
    pub fn new(dir: PathBuf) -> Self {
        Self::with_name(dir, None)
    }

    pub fn with_name(dir: PathBuf, name: Option<String>) -> Self {
        let mut info = ProjectInfo::read(&dir);
        if let Some(name) = &name {
            info.name.clone_from(name);
        }
        Self {
            dir,
            name,
            info,
            read_at: Instant::now(),
        }
    }

    pub fn info(&self) -> &ProjectInfo {
        &self.info
    }

    /// The new label when it changed since the last read; `None` when unchanged or not due.
    pub fn poll(&mut self, now: Instant) -> Option<&ProjectInfo> {
        if now.duration_since(self.read_at) < REFRESH {
            return None;
        }
        self.read_at = now;
        let mut info = ProjectInfo::read(&self.dir);
        if let Some(name) = &self.name {
            info.name.clone_from(name);
        }
        if info == self.info {
            return None;
        }
        self.info = info;
        Some(&self.info)
    }
}

/// The branch checked out in the repository containing `start`.
fn read_branch(start: &Path) -> Option<String> {
    let dot_git = start
        .ancestors()
        .map(|d| d.join(".git"))
        .find(|p| p.exists())?;
    let git_dir = if dot_git.is_file() {
        // Worktrees and submodules: `.git` is a file holding `gitdir: <path>`.
        let text = std::fs::read_to_string(&dot_git).ok()?;
        let target = text.trim().strip_prefix("gitdir:")?.trim();
        dot_git.parent()?.join(target)
    } else {
        dot_git
    };
    let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    parse_head(&head)
}

fn parse_head(head: &str) -> Option<String> {
    let head = head.trim();
    if let Some(reference) = head.strip_prefix("ref:") {
        let reference = reference.trim();
        let name = reference
            .strip_prefix("refs/heads/")
            .or_else(|| reference.strip_prefix("refs/"))
            .unwrap_or(reference);
        return (!name.is_empty()).then(|| name.to_string());
    }
    let is_commit = head.len() >= 7 && head.chars().all(|c| c.is_ascii_hexdigit());
    is_commit.then(|| head[..7].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head_names_the_branch_or_short_commit() {
        assert_eq!(
            parse_head("ref: refs/heads/feat/x\n").as_deref(),
            Some("feat/x")
        );
        assert_eq!(
            parse_head("ref: refs/remotes/origin/main").as_deref(),
            Some("remotes/origin/main")
        );
        assert_eq!(
            parse_head("3f2a9c1d0e4b5a6978877665544332211aabbccd\n").as_deref(),
            Some("3f2a9c1")
        );
        assert_eq!(parse_head(""), None);
        assert_eq!(parse_head("garbage"), None);
    }

    #[test]
    fn reads_the_branch_from_a_parent_repository_and_a_worktree_file() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("proj");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        let sub = repo.join("src/ui");
        std::fs::create_dir_all(&sub).unwrap();
        assert_eq!(
            ProjectInfo::read(&sub),
            ProjectInfo {
                name: "ui".into(),
                branch: Some("main".into())
            }
        );

        let worktree = root.path().join("wt");
        let wt_git = repo.join(".git/worktrees/wt");
        std::fs::create_dir_all(&wt_git).unwrap();
        std::fs::write(wt_git.join("HEAD"), "ref: refs/heads/topic\n").unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", wt_git.display()),
        )
        .unwrap();
        assert_eq!(read_branch(&worktree).as_deref(), Some("topic"));
    }

    #[test]
    fn watcher_reports_a_checkout_only_after_the_refresh_interval() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join(".git")).unwrap();
        let head = root.path().join(".git/HEAD");
        std::fs::write(&head, "ref: refs/heads/main\n").unwrap();
        let mut watcher = ProjectWatcher::new(root.path().to_path_buf());
        assert_eq!(watcher.info().branch.as_deref(), Some("main"));

        std::fs::write(&head, "ref: refs/heads/next\n").unwrap();
        let start = watcher.read_at;
        assert!(watcher.poll(start + Duration::from_millis(500)).is_none());
        let changed = watcher.poll(start + REFRESH).cloned();
        assert_eq!(changed.and_then(|i| i.branch).as_deref(), Some("next"));
        assert!(watcher.poll(start + REFRESH * 2).is_none(), "unchanged");
    }

    #[test]
    fn watcher_keeps_project_name_and_reads_workspace_branch() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join(".git")).unwrap();
        let head = root.path().join(".git/HEAD");
        std::fs::write(&head, "ref: refs/heads/okeanos/session/id\n").unwrap();
        let mut watcher =
            ProjectWatcher::with_name(root.path().to_path_buf(), Some("project".into()));
        assert_eq!(watcher.info().name, "project");
        assert_eq!(watcher.info().branch.as_deref(), Some("okeanos/session/id"));

        std::fs::write(&head, "ref: refs/heads/topic\n").unwrap();
        let changed = watcher.poll(watcher.read_at + REFRESH).unwrap();
        assert_eq!(changed.name, "project");
        assert_eq!(changed.branch.as_deref(), Some("topic"));
    }
}
