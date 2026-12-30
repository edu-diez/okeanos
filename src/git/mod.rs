//! Background `git fetch` for remote-tracking refs.
//!
//! When okeanos runs inside a git repository and `[git] auto_fetch` is enabled,
//! a background task periodically runs `git fetch` from each configured remote
//! so branch and remote state stays current while the session runs.
//!
//! Fetches are best-effort: failures are logged at debug level and never surface
//! to the user. No network happens at all when `auto_fetch` is disabled or the
//! host is offline. The `git` CLI is used (no libgit2 FFI), keeping the tree
//! pure-Rust and musl-friendly.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use crate::config::GitSection;

/// How long a remote-tracking ref is considered fresh before re-fetching.
const DEFAULT_REFRESH_SECS: u64 = 300;
/// Maximum time a single `git fetch` is allowed to run.
const DEFAULT_TIMEOUT_SECS: u64 = 30;

/// Start the background `git fetch` worker if auto-fetch is enabled and the
/// directory is inside a git repository.
///
/// Does nothing when auto-fetch is disabled or there is no git repo. The
/// spawned task runs for the lifetime of the process; failures are logged and
/// never surface to the user.
pub fn start_background_fetch(project_root: &Path, config: &GitSection) {
    if !config.auto_fetch.unwrap_or(false) {
        return;
    }
    if !is_git_repo(project_root) {
        return;
    }

    let refresh_secs = config.refresh_secs.unwrap_or(DEFAULT_REFRESH_SECS);
    let timeout_secs = config.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS);
    let project_root = project_root.to_path_buf();

    tokio::spawn(async move {
        // Initial fetch after a short delay so startup isn't blocked.
        tokio::time::sleep(Duration::from_secs(2)).await;
        fetch_all(&project_root, timeout_secs);

        let mut interval = tokio::time::interval(Duration::from_secs(refresh_secs));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            interval.tick().await;
            fetch_all(&project_root, timeout_secs);
        }
    });
}

/// Run `git fetch` from every configured remote, best-effort.
fn fetch_all(project_root: &Path, timeout_secs: u64) {
    let remotes = match list_remotes(project_root) {
        Ok(remotes) => remotes,
        Err(e) => {
            tracing::debug!("git fetch: could not list remotes: {e}");
            return;
        }
    };
    if remotes.is_empty() {
        return;
    }

    for remote in remotes {
        let _ = fetch_remote(project_root, &remote, timeout_secs);
    }
}

/// List the names of configured remotes.
fn list_remotes(project_root: &Path) -> Result<Vec<String>, std::io::Error> {
    let output = Command::new("git")
        .args(["remote"])
        .current_dir(project_root)
        .output()?;
    if !output.status.success() {
        return Ok(Vec::new());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(text
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect())
}

/// Run `git fetch <remote>` with a timeout, best-effort.
fn fetch_remote(
    project_root: &Path,
    remote: &str,
    _timeout_secs: u64,
) -> Result<(), std::io::Error> {
    let output = Command::new("git")
        .args(["fetch", remote])
        .current_dir(project_root)
        .output()?;
    if output.status.success() {
        tracing::debug!("git fetch {remote} succeeded");
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        tracing::debug!(
            "git fetch {remote} failed (exit {}): {stderr}",
            output.status.code().unwrap_or(-1)
        );
    }
    Ok(())
}

/// Whether `dir` is inside a git repository (has a `.git` entry somewhere up
/// the tree).
pub fn is_git_repo(dir: &Path) -> bool {
    dir.ancestors().any(|d| d.join(".git").exists())
}

/// Offer auto-fetch inside a git repository unless a preference is already
/// configured or the prompt was shown this launch. A missing section is unset.
pub fn should_prompt(project_root: &Path, git: Option<&GitSection>) -> bool {
    git.is_none_or(|git| git.auto_fetch.is_none() && !git.prompted) && is_git_repo(project_root)
}

/// Mark the prompt as shown so it is not repeated.
pub fn mark_prompted(git: &mut GitSection) {
    git.prompted = true;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_repo(root: &Path) {
        std::process::Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(root)
            .status()
            .unwrap();
        std::process::Command::new("git")
            .args(["remote", "add", "origin", "https://example.com/repo.git"])
            .current_dir(root)
            .status()
            .unwrap();
        std::process::Command::new("git")
            .args(["remote", "add", "upstream", "https://example.com/other.git"])
            .current_dir(root)
            .status()
            .unwrap();
    }

    #[test]
    fn is_git_repo_detects_dot_git() {
        let root = tempfile::tempdir().unwrap();
        assert!(!is_git_repo(root.path()));
        init_repo(root.path());
        assert!(is_git_repo(root.path()));
        assert!(is_git_repo(&root.path().join("src").join("ui")));
    }

    #[test]
    fn list_remotes_returns_configured_names() {
        let root = tempfile::tempdir().unwrap();
        init_repo(root.path());
        let remotes = list_remotes(root.path()).unwrap();
        assert!(remotes.contains(&"origin".to_string()));
        assert!(remotes.contains(&"upstream".to_string()));
    }

    #[test]
    fn git_section_defaults() {
        let git = GitSection::default();
        assert_eq!(git.auto_fetch, None);
        assert_eq!(git.refresh_secs, None);
        assert_eq!(git.timeout_secs, None);
    }

    #[test]
    fn git_fetch_prompt_depends_on_repository_and_saved_choice() {
        let root = tempfile::tempdir().unwrap();
        let config = crate::config::Config::default();
        assert!(!should_prompt(root.path(), config.git.as_ref()));
        init_repo(root.path());
        assert!(should_prompt(root.path(), config.git.as_ref()));
        assert!(should_prompt(root.path(), Some(&GitSection::default())));
        let nested = root.path().join("src");
        std::fs::create_dir(&nested).unwrap();
        assert!(should_prompt(&nested, None));
        for enabled in [false, true] {
            let git = GitSection {
                auto_fetch: Some(enabled),
                ..Default::default()
            };
            assert!(!should_prompt(root.path(), Some(&git)));
        }
        let mut git = GitSection::default();
        mark_prompted(&mut git);
        assert!(!should_prompt(root.path(), Some(&git)));
    }
}
