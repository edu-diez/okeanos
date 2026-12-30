//! Shared file IO helpers for the built-in file tools: atomic writes, stale-read
//! detection and line-ending / BOM preservation.

use crate::tool::tool_trait::ToolError;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Reads larger than this are refused so a huge file cannot exhaust memory.
pub const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;

static STAMPS: Mutex<Option<HashMap<PathBuf, Vec<u8>>>> = Mutex::new(None);

fn key(path: &Path) -> PathBuf {
    std::fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf())
}

fn digest(bytes: &[u8]) -> Vec<u8> {
    Sha256::digest(bytes).as_slice().to_vec()
}

/// Remember the content of `path` as last seen by the model.
pub fn record(path: &Path, bytes: &[u8]) {
    let mut guard = STAMPS.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .get_or_insert_with(HashMap::new)
        .insert(key(path), digest(bytes));
}

/// Fail if the model previously saw `path` and its content has since changed
/// (another tool, a subagent or the user). Files never read are not checked.
pub fn check_unchanged(path: &Path, current: &[u8]) -> Result<(), ToolError> {
    let guard = STAMPS.lock().unwrap_or_else(|e| e.into_inner());
    match guard.as_ref().and_then(|m| m.get(&key(path))) {
        Some(seen) if *seen != digest(current) => Err(ToolError::ExecutionFailed(format!(
            "'{}' changed since you last read it; read it again before modifying it",
            path.display()
        ))),
        _ => Ok(()),
    }
}

/// Read a regular file with a size cap. Missing files yield `None`.
///
/// The cap is enforced while reading, so a file that grows after the size check
/// is still refused, and special files (devices, FIFOs) are rejected.
pub fn read_existing(path: &Path) -> Result<Option<Vec<u8>>, ToolError> {
    read_existing_checked(path, &|_| Ok(()))
}

/// [`read_existing`], running `check` on the real path of the file actually opened
/// (see [`opened_path`]) before reading it, so a path re-pointed after an earlier
/// check cannot redirect the read.
pub fn read_existing_checked(
    path: &Path,
    check: &dyn Fn(&Path) -> Result<(), ToolError>,
) -> Result<Option<Vec<u8>>, ToolError> {
    use std::io::Read;
    let fail = |e: std::io::Error| {
        ToolError::ExecutionFailed(format!("failed to read '{}': {e}", path.display()))
    };
    let not_regular =
        || ToolError::ExecutionFailed(format!("'{}' is not a regular file", path.display()));
    let too_large = |len: u64| {
        ToolError::ExecutionFailed(format!(
            "'{}' is too large ({len} bytes, limit {MAX_FILE_BYTES})",
            path.display()
        ))
    };
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(fail(e)),
    };
    if !meta.is_file() {
        return Err(not_regular());
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(too_large(meta.len()));
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    // Never block on open if the path was swapped for a FIFO after the check above.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, nix::libc::O_NONBLOCK);
    let file = match options.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(fail(e)),
    };
    if !file.metadata().map_err(fail)?.is_file() {
        return Err(not_regular());
    }
    check(&opened_path(&file, path).map_err(fail)?)?;
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(fail)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(too_large(bytes.len() as u64));
    }
    Ok(Some(bytes))
}

/// Write `bytes` to `path` atomically: a sibling temp file is fsynced and
/// renamed over the target, so a crash never leaves a truncated file.
/// Symlinks are written through to their target.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    atomic_write_checked(path, bytes, &|_| Ok(()))
}

/// [`atomic_write`], running `check` on the final path as located through the temp
/// file actually created (its real directory, see [`opened_path`]) before writing.
/// The temp name is unique, so the final rename only succeeds in the directory that
/// was checked.
pub fn atomic_write_checked(
    path: &Path,
    bytes: &[u8],
    check: &dyn Fn(&Path) -> Result<(), ToolError>,
) -> std::io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let dir = target.parent().unwrap_or_else(|| Path::new("."));
    let tmp = dir.join(format!(".okeanos-tmp-{}", uuid::Uuid::new_v4().simple()));

    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        let created = opened_path(&file, &tmp)?;
        let final_path = match target.file_name() {
            Some(name) => created.with_file_name(name),
            None => created,
        };
        check(&final_path).map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::PermissionDenied, e.to_string())
        })?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        if let Ok(meta) = std::fs::metadata(&target) {
            let _ = std::fs::set_permissions(&tmp, meta.permissions());
        }
        std::fs::rename(&tmp, &target)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// The real path of the object `file` refers to, so checks bind to what was opened
/// rather than to a name that can be re-pointed afterwards. Symlinks, junctions and
/// other reparse points are resolved. `path` is the name it was opened by.
pub fn opened_path(file: &std::fs::File, path: &Path) -> std::io::Result<PathBuf> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
        let _ = path;
        let mut buf = vec![0u16; 512];
        loop {
            // SAFETY: valid open handle; `buf` holds `buf.len()` u16s.
            let n = unsafe {
                GetFinalPathNameByHandleW(
                    file.as_raw_handle(),
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    0,
                )
            } as usize;
            if n == 0 {
                return Err(std::io::Error::last_os_error());
            }
            if n < buf.len() {
                buf.truncate(n);
                return Ok(PathBuf::from(std::ffi::OsString::from_wide(&buf)));
            }
            buf.resize(n + 1, 0);
        }
    }
    #[cfg(not(windows))]
    {
        // Resolve the name, then prove it still names the very object that is open.
        let real = std::fs::canonicalize(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let (open, named) = (file.metadata()?, std::fs::metadata(&real)?);
            if (open.dev(), open.ino()) != (named.dev(), named.ino()) {
                return Err(std::io::Error::other(
                    "the path changed while it was being opened",
                ));
            }
        }
        #[cfg(not(unix))]
        let _ = file;
        Ok(real)
    }
}

const BOM: &str = "\u{feff}";

/// Text plus the formatting details that must survive an edit.
pub struct TextFormat {
    pub bom: bool,
    pub crlf: bool,
}

/// Decode `bytes` as UTF-8, normalising a BOM and uniform CRLF endings so
/// edits match regardless of platform. Returns the normalised text and the
/// format to restore with [`TextFormat::restore`].
pub fn decode(path: &Path, bytes: Vec<u8>) -> Result<(String, TextFormat), ToolError> {
    let text = String::from_utf8(bytes).map_err(|_| {
        ToolError::ExecutionFailed(format!(
            "'{}' is not valid UTF-8; refusing to modify it to avoid corrupting it",
            path.display()
        ))
    })?;
    let (bom, text) = match text.strip_prefix(BOM) {
        Some(rest) => (true, rest.to_string()),
        None => (false, text),
    };
    // Only treat the file as CRLF when no bare LF exists, so mixed files are untouched.
    let crlf = text.contains("\r\n") && !text.replace("\r\n", "").contains('\n');
    let text = if crlf {
        text.replace("\r\n", "\n")
    } else {
        text
    };
    Ok((text, TextFormat { bom, crlf }))
}

impl TextFormat {
    pub fn plain() -> Self {
        Self {
            bom: false,
            crlf: false,
        }
    }

    /// Re-apply the original BOM and line endings.
    pub fn restore(&self, text: &str) -> Vec<u8> {
        let body = if self.crlf {
            text.replace("\r\n", "\n").replace('\n', "\r\n")
        } else {
            text.to_string()
        };
        let mut out = Vec::with_capacity(body.len() + 3);
        if self.bom {
            out.extend_from_slice(BOM.as_bytes());
        }
        out.extend_from_slice(body.as_bytes());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_replaces_and_leaves_no_temp() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.txt");
        std::fs::write(&p, "old").unwrap();
        atomic_write(&p, b"new").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "new");
        let leftovers = std::fs::read_dir(dir.path()).unwrap().count();
        assert_eq!(leftovers, 1);
    }

    #[test]
    fn stale_read_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("b.txt");
        std::fs::write(&p, "v1").unwrap();
        check_unchanged(&p, b"v1").unwrap();
        record(&p, b"v1");
        check_unchanged(&p, b"v1").unwrap();
        assert!(check_unchanged(&p, b"v2").is_err());
    }

    #[test]
    fn read_existing_refuses_non_regular_files() {
        let dir = tempfile::tempdir().unwrap();
        let err = read_existing(dir.path()).unwrap_err().to_string();
        assert!(err.contains("not a regular file"), "{err}");
        #[cfg(unix)]
        {
            let err = read_existing(Path::new("/dev/zero"))
                .unwrap_err()
                .to_string();
            assert!(err.contains("not a regular file"), "{err}");
        }
    }

    #[test]
    fn checks_bind_to_the_opened_object() {
        let dir = tempfile::tempdir().unwrap();
        let real_dir = std::fs::canonicalize(dir.path()).unwrap();
        let file = dir.path().join("real.txt");
        std::fs::write(&file, "x").unwrap();
        let seen = Mutex::new(Vec::new());
        let record = |p: &Path| -> Result<(), ToolError> {
            seen.lock().unwrap().push(p.to_path_buf());
            Ok(())
        };
        let deny = |_: &Path| -> Result<(), ToolError> {
            Err(ToolError::ExecutionFailed("blocked".into()))
        };

        read_existing_checked(&file, &record).unwrap();
        assert!(read_existing_checked(&file, &deny).is_err());
        let new = dir.path().join("new.txt");
        atomic_write_checked(&new, b"y", &record).unwrap();
        let blocked = dir.path().join("blocked.txt");
        assert!(atomic_write_checked(&blocked, b"y", &deny).is_err());
        assert!(!blocked.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
        assert_eq!(
            *seen.lock().unwrap(),
            [real_dir.join("real.txt"), real_dir.join("new.txt")]
        );

        // A link is checked as its target, not as its name.
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&file, dir.path().join("link.txt"));
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(&file, dir.path().join("link.txt"));
        if linked.is_ok() {
            seen.lock().unwrap().clear();
            read_existing_checked(&dir.path().join("link.txt"), &record).unwrap();
            assert_eq!(*seen.lock().unwrap(), [real_dir.join("real.txt")]);
        }
    }

    #[test]
    fn crlf_and_bom_round_trip() {
        let p = Path::new("x");
        let raw = "\u{feff}a\r\nb\r\n".as_bytes().to_vec();
        let (text, fmt) = decode(p, raw.clone()).unwrap();
        assert_eq!(text, "a\nb\n");
        assert_eq!(fmt.restore(&text), raw);
    }

    #[test]
    fn mixed_endings_untouched_and_invalid_utf8_rejected() {
        let p = Path::new("x");
        let (text, fmt) = decode(p, b"a\r\nb\n".to_vec()).unwrap();
        assert_eq!(text, "a\r\nb\n");
        assert!(!fmt.crlf);
        assert!(decode(p, vec![0xff, 0xfe, 0x00]).is_err());
    }
}
