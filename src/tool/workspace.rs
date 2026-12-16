//! Workspace confinement for mutating file tools (`write`, `edit`, `delete`).
//!
//! Writes must land inside the configured roots (project root plus any
//! `permissions.extra_write_roots`). Paths are resolved through symlinks, `..`
//! cannot be used to escape, and `.git` internals and `.env*` files are always
//! protected. Reads of credential files (`.env*`, `~/.ssh`, keys, tokens) are
//! refused unless `permissions.protect_secrets = false`; other reads stay
//! unrestricted. When no roots are installed (library
//! use, unit tests) nothing is confined.

use crate::tool::tool_trait::ToolError;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};

static ROOTS: RwLock<Option<Vec<PathBuf>>> = RwLock::new(None);
static PROTECT_SECRETS: AtomicBool = AtomicBool::new(true);

/// Immutable execution settings owned by one agent session.
#[derive(Debug)]
pub struct WorkspaceScope {
    base_dir: PathBuf,
    roots: Vec<PathBuf>,
    sandbox: crate::tool::sandbox::SandboxPolicy,
    protect_secrets: bool,
    env_allowlist: Option<Vec<String>>,
    jobs: Arc<crate::tool::builtin::jobs::JobManager>,
}

impl WorkspaceScope {
    /// Create a scope after validating every required directory.
    pub fn new(
        base_dir: &Path,
        extra_write_roots: impl IntoIterator<Item = PathBuf>,
        sandbox: crate::tool::sandbox::SandboxPolicy,
        protect_secrets: bool,
        env_allowlist: Option<Vec<String>>,
    ) -> Result<Arc<Self>, String> {
        let base_dir = canonical_directory(base_dir)?;
        let mut roots = vec![base_dir.clone()];
        for root in extra_write_roots {
            roots.push(canonical_directory(&root)?);
        }
        let mut sandbox = sandbox;
        sandbox.roots = roots.clone();
        Ok(Arc::new(Self {
            base_dir,
            roots,
            sandbox,
            protect_secrets,
            env_allowlist,
            jobs: Arc::new(crate::tool::builtin::jobs::JobManager::new()),
        }))
    }

    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    pub fn for_workspace(&self, base_dir: &Path) -> Result<Arc<Self>, String> {
        let extra_roots = self
            .roots
            .iter()
            .filter(|root| **root != self.base_dir)
            .cloned()
            .collect::<Vec<_>>();
        Self::new(
            base_dir,
            extra_roots,
            self.sandbox.clone(),
            self.protect_secrets,
            self.env_allowlist.clone(),
        )
    }

    pub fn resolve_path(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.base_dir.join(path)
        }
    }

    pub fn guard_write(&self, path: &Path) -> Result<(), ToolError> {
        check_write_in(&self.roots, &self.resolve_path(path))
    }

    pub fn guard_read(&self, path: &Path) -> Result<(), ToolError> {
        if !self.protect_secrets {
            return Ok(());
        }
        let path = self.resolve_path(path);
        let target = std::fs::canonicalize(&path).ok();
        if is_secret_path(&path) || target.as_deref().is_some_and(is_secret_path) {
            return Err(ToolError::ExecutionFailed(format!(
                "read of '{}' blocked: it looks like a credentials file \
                 (set permissions.protect_secrets = false to allow)",
                path.display()
            )));
        }
        Ok(())
    }

    pub fn guard_run(&self, program: &str, args: &[String]) -> Result<(), ToolError> {
        let (name, targets) = command_write_targets(program, args);
        for target in targets {
            self.guard_write(Path::new(&target))
                .map_err(|e| ToolError::ExecutionFailed(format!("`{name}` blocked: {e}")))?;
        }
        Ok(())
    }

    pub fn sandbox(&self) -> &crate::tool::sandbox::SandboxPolicy {
        &self.sandbox
    }

    pub fn env_allowlist(&self) -> Option<&[String]> {
        self.env_allowlist.as_deref()
    }

    pub fn protects_secrets(&self) -> bool {
        self.protect_secrets
    }

    pub(crate) fn jobs(&self) -> &Arc<crate::tool::builtin::jobs::JobManager> {
        &self.jobs
    }
}

fn canonical_directory(path: &Path) -> Result<PathBuf, String> {
    let canonical = std::fs::canonicalize(path).map_err(|e| {
        format!(
            "cannot resolve workspace directory '{}': {e}",
            path.display()
        )
    })?;
    if !canonical.is_dir() {
        return Err(format!(
            "workspace path '{}' is not a directory",
            path.display()
        ));
    }
    Ok(canonical)
}

/// Enable or disable the credential-file read guard (default: enabled).
pub fn set_protect_secrets(on: bool) {
    PROTECT_SECRETS.store(on, Ordering::Relaxed);
}

/// Whether credential files are currently hidden from `read` and `grep`.
pub fn protects_secrets() -> bool {
    PROTECT_SECRETS.load(Ordering::Relaxed)
}

/// Whether `path` looks like a credential file: `.env*` (except templates),
/// SSH/cloud config dirs, key material, token files and okeanos' own config.
pub fn is_secret_path(path: &Path) -> bool {
    let comps: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n.to_string_lossy().to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    let Some((name, dirs)) = comps.split_last() else {
        return false;
    };
    if dirs
        .iter()
        .any(|d| matches!(d.as_str(), ".ssh" | ".aws" | ".gnupg" | ".kube" | ".azure"))
    {
        return true;
    }
    if name == ".env" {
        return true;
    }
    if let Some(suffix) = name.strip_prefix(".env.") {
        return !matches!(
            suffix,
            "example" | "sample" | "template" | "dist" | "defaults"
        );
    }
    if matches!(
        name.as_str(),
        ".netrc"
            | "_netrc"
            | ".npmrc"
            | ".pypirc"
            | ".git-credentials"
            | "id_rsa"
            | "id_dsa"
            | "id_ecdsa"
            | "id_ed25519"
            | "credentials"
            | "credentials.json"
    ) {
        return true;
    }
    if name == "config.toml" && dirs.last().is_some_and(|d| d == "okeanos") {
        return true;
    }
    matches!(
        Path::new(name).extension().and_then(|e| e.to_str()),
        Some("pem" | "p12" | "pfx" | "key")
    )
}

/// Refuse to read credential files (see [`is_secret_path`]). Symlinks are
/// resolved so a link cannot hide the target's name.
pub fn guard_read(path: &Path) -> Result<(), ToolError> {
    if !PROTECT_SECRETS.load(Ordering::Relaxed) {
        return Ok(());
    }
    let target = std::fs::canonicalize(path).ok();
    if is_secret_path(path) || target.as_deref().is_some_and(is_secret_path) {
        return Err(ToolError::ExecutionFailed(format!(
            "read of '{}' blocked: it looks like a credentials file \
             (set permissions.protect_secrets = false to allow)",
            path.display()
        )));
    }
    Ok(())
}

/// Best-effort check of the paths a mutating command line will touch, so
/// `run` cannot trivially bypass the write confinement of `write`/`edit`.
/// It only knows common programs; the OS sandbox is the real boundary.
pub fn guard_run(program: &str, args: &[String]) -> Result<(), ToolError> {
    let (name, targets) = command_write_targets(program, args);
    for target in targets {
        guard_write(Path::new(&target))
            .map_err(|e| ToolError::ExecutionFailed(format!("`{name}` blocked: {e}")))?;
    }
    Ok(())
}

/// Shells whose script may redirect output with `>` or `>>`.
const SHELLS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "cmd",
    "powershell",
    "pwsh",
];

/// Program name and the paths a command line will write to, best effort:
/// operands of common file commands, `dd of=`, and redirections in shell scripts.
fn command_write_targets(program: &str, args: &[String]) -> (String, Vec<String>) {
    let name = Path::new(program)
        .file_stem()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let operands = || {
        args.iter()
            .filter(|a| !a.starts_with('-') && !a.is_empty())
            .map(String::as_str)
    };
    let mut targets: Vec<String> = match name.as_str() {
        "tee" | "touch" | "mkdir" | "truncate" | "rm" | "rmdir" | "del" | "erase" | "rd"
        | "ren" | "rename" | "mv" | "move" => operands().map(str::to_string).collect(),
        "cp" | "copy" | "ln" | "rsync" | "install" => operands()
            .next_back()
            .map(str::to_string)
            .into_iter()
            .collect(),
        "chmod" | "chown" | "chgrp" => operands().skip(1).map(str::to_string).collect(),
        "sed"
            if args
                .iter()
                .any(|a| a == "--in-place" || (a.starts_with("-i"))) =>
        {
            operands().skip(1).map(str::to_string).collect()
        }
        "dd" => args
            .iter()
            .filter_map(|a| a.strip_prefix("of="))
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    };
    if SHELLS.contains(&name.as_str()) {
        targets.extend(args.iter().flat_map(|a| redirect_targets(a)));
    }
    (name, targets)
}

/// Targets of `>` and `>>` redirections in a shell script. Descriptor
/// duplication (`2>&1`, `>&2`) and the null devices are not file writes.
fn redirect_targets(script: &str) -> Vec<String> {
    let mut targets = Vec::new();
    let mut chars = script.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '>' {
            continue;
        }
        while chars.peek() == Some(&'>') {
            chars.next();
        }
        if chars.peek() == Some(&'&') {
            chars.next();
            continue;
        }
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        let mut token = String::new();
        let mut quote: Option<char> = None;
        while let Some(&c) = chars.peek() {
            match quote {
                Some(q) if c == q => quote = None,
                Some(_) => token.push(c),
                None if c == '"' || c == '\'' => quote = Some(c),
                None if c.is_whitespace() || matches!(c, ';' | '&' | '|' | ')' | '<' | '>') => {
                    break;
                }
                None => token.push(c),
            }
            chars.next();
        }
        let null_device = token.eq_ignore_ascii_case("nul")
            || matches!(token.as_str(), "/dev/null" | "/dev/stdout" | "/dev/stderr");
        if !token.is_empty() && !null_device {
            targets.push(token);
        }
    }
    targets
}

/// Install the writable roots for this process. Roots that cannot be
/// canonicalized are skipped; an empty result leaves writes unconfined.
pub fn set_roots(roots: impl IntoIterator<Item = PathBuf>) {
    let roots: Vec<PathBuf> = roots
        .into_iter()
        .filter_map(|r| std::fs::canonicalize(r).ok())
        .collect();
    *ROOTS.write().unwrap_or_else(|e| e.into_inner()) = (!roots.is_empty()).then_some(roots);
}

/// Validate that `path` may be mutated under the installed roots.
pub fn guard_write(path: &Path) -> Result<(), ToolError> {
    let roots = ROOTS.read().unwrap_or_else(|e| e.into_inner());
    match roots.as_deref() {
        Some(roots) => check_write_in(roots, path),
        None => Ok(()),
    }
}

/// Core check against explicit (already canonical) roots.
pub fn check_write_in(roots: &[PathBuf], path: &Path) -> Result<(), ToolError> {
    let resolved = resolve(path)?;
    let Some((root, rel)) = roots
        .iter()
        .find_map(|r| resolved.strip_prefix(r).ok().map(|rel| (r, rel)))
    else {
        return Err(denied(path, "outside the workspace roots"));
    };
    if rel.as_os_str().is_empty() {
        return Err(denied(
            path,
            &format!("is a workspace root ({})", root.display()),
        ));
    }
    for comp in rel.components() {
        if let Component::Normal(name) = comp {
            let name = name.to_string_lossy().to_ascii_lowercase();
            if name == ".git" {
                return Err(denied(path, "is inside .git, which is protected"));
            }
        }
    }
    if let Some(name) = rel
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        && (name == ".env" || name.starts_with(".env."))
    {
        return Err(denied(
            path,
            "is an environment/secrets file, which is protected",
        ));
    }
    Ok(())
}

fn denied(path: &Path, why: &str) -> ToolError {
    ToolError::ExecutionFailed(format!("write to '{}' blocked: path {why}", path.display()))
}

/// Make `path` absolute and resolve symlinks in its existing prefix. The
/// not-yet-existing tail may not contain `..`.
fn resolve(path: &Path) -> Result<PathBuf, ToolError> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| ToolError::ExecutionFailed(format!("cannot resolve cwd: {e}")))?
            .join(path)
    };

    let mut existing = abs;
    let mut tail = Vec::new();
    while !existing.exists() {
        match existing.file_name() {
            Some(name) => tail.push(name.to_os_string()),
            None => return Err(denied(path, "cannot be resolved")),
        }
        if !existing.pop() {
            return Err(denied(path, "cannot be resolved"));
        }
    }
    let mut resolved = std::fs::canonicalize(&existing).map_err(|e| {
        ToolError::ExecutionFailed(format!("cannot resolve '{}': {e}", path.display()))
    })?;
    resolved.extend(tail.into_iter().rev());
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn roots(dir: &Path) -> Vec<PathBuf> {
        vec![std::fs::canonicalize(dir).unwrap()]
    }

    #[test]
    fn allows_new_and_existing_files_inside_root() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "x").unwrap();
        let r = roots(dir.path());
        assert!(check_write_in(&r, &dir.path().join("a.txt")).is_ok());
        assert!(check_write_in(&r, &dir.path().join("new/deep/b.txt")).is_ok());
    }

    #[test]
    fn blocks_outside_root_and_dotdot_escape() {
        let dir = tempdir().unwrap();
        let other = tempdir().unwrap();
        let r = roots(dir.path());
        assert!(check_write_in(&r, &other.path().join("x.txt")).is_err());
        assert!(check_write_in(&r, &dir.path().join("missing/../../x.txt")).is_err());
    }

    #[test]
    fn session_scopes_keep_roots_and_relative_paths_independent() {
        let launch = tempdir().unwrap();
        let first = tempdir().unwrap();
        let second = tempdir().unwrap();
        let scope = |root: &Path| {
            WorkspaceScope::new(
                root,
                [],
                crate::tool::sandbox::SandboxPolicy::default(),
                true,
                None,
            )
            .unwrap()
        };
        let a = scope(first.path());
        let b = scope(second.path());
        let target = second.path().join("created.txt");

        assert_eq!(
            a.resolve_path(Path::new("created.txt")),
            first.path().canonicalize().unwrap().join("created.txt")
        );
        assert!(a.guard_write(&target).is_err());
        assert!(b.guard_write(Path::new("created.txt")).is_ok());
        assert!(!launch.path().join("created.txt").exists());
    }

    #[test]
    fn child_scope_rebinds_base_without_inheriting_parent_workspace() {
        let parent = tempdir().unwrap();
        let child = tempdir().unwrap();
        let extra = tempdir().unwrap();
        let scope = WorkspaceScope::new(
            parent.path(),
            [extra.path().to_path_buf()],
            crate::tool::sandbox::SandboxPolicy::default(),
            true,
            None,
        )
        .unwrap();
        let child_scope = scope.for_workspace(child.path()).unwrap();

        assert!(child_scope.guard_write(&child.path().join("file")).is_ok());
        assert!(
            child_scope
                .guard_write(&parent.path().join("file"))
                .is_err()
        );
        assert!(child_scope.guard_write(&extra.path().join("file")).is_ok());
        assert_eq!(child_scope.sandbox().roots.len(), 2);
        assert!(
            child_scope
                .sandbox()
                .roots
                .contains(&child.path().canonicalize().unwrap())
        );
    }

    #[test]
    fn session_scope_rejects_non_directory_roots() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("not-a-directory");
        std::fs::write(&file, "").unwrap();
        let error = WorkspaceScope::new(
            &file,
            [],
            crate::tool::sandbox::SandboxPolicy::default(),
            true,
            None,
        )
        .unwrap_err();
        assert!(error.contains("not a directory"));
    }

    #[test]
    fn shell_redirections_are_checked_as_writes() {
        let dir = tempdir().unwrap();
        let other = tempdir().unwrap();
        let r = roots(dir.path());

        let outside = other.path().join("x.txt");
        let (_, targets) = command_write_targets(
            "cmd",
            &["/C".into(), format!("echo hi > {}", outside.display())],
        );
        assert_eq!(targets.len(), 1);
        assert!(check_write_in(&r, Path::new(&targets[0])).is_err());

        let (_, targets) = command_write_targets(
            "sh",
            &[
                "-c".into(),
                "echo a > ANSWER.txt 2>&1 && ls 2>/dev/null >> log.txt".into(),
            ],
        );
        assert_eq!(targets, ["ANSWER.txt", "log.txt"]);

        let (_, targets) = command_write_targets("cmd", &["/C".into(), "dir 2>nul".into()]);
        assert!(targets.is_empty());

        // Redirections only matter for shells, not for other programs' arguments.
        let (_, targets) = command_write_targets("git", &["log".into(), "a > b".into()]);
        assert!(targets.is_empty());
    }

    #[test]
    fn protects_git_env_and_root() {
        let dir = tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        let r = roots(dir.path());
        assert!(check_write_in(&r, &dir.path().join(".git/hooks/pre-commit")).is_err());
        assert!(check_write_in(&r, &dir.path().join(".env")).is_err());
        assert!(check_write_in(&r, &dir.path().join("sub/.env.local")).is_err());
        assert!(check_write_in(&r, dir.path()).is_err());
        assert!(check_write_in(&r, &dir.path().join(".gitignore")).is_ok());
    }

    #[test]
    fn secret_paths() {
        for p in [
            ".env",
            "app/.env.local",
            "/home/u/.ssh/config",
            "id_ed25519",
            "certs/server.pem",
            "/home/u/.config/okeanos/config.toml",
            ".npmrc",
        ] {
            assert!(is_secret_path(Path::new(p)), "{p}");
        }
        for p in [
            ".env.example",
            "src/main.rs",
            "id_rsa.pub",
            "config.toml",
            "README.md",
        ] {
            assert!(!is_secret_path(Path::new(p)), "{p}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn blocks_symlink_escape() {
        let dir = tempdir().unwrap();
        let other = tempdir().unwrap();
        std::os::unix::fs::symlink(other.path(), dir.path().join("link")).unwrap();
        let r = roots(dir.path());
        assert!(check_write_in(&r, &dir.path().join("link/x.txt")).is_err());
    }
}
