//! Append-only JSONL session logging with rotation and compression.

use crate::config::RotationSection;
use crate::events::{Event, MessageRole};
use crate::session::header::{
    SESSION_FORMAT_VERSION, SessionEntry, SessionError, SessionHeader, SessionInfo,
    current_timestamp, generate_session_id,
};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

/// Active session data.
#[derive(Debug)]
#[allow(dead_code)]
struct ActiveSession {
    id: String,
    path: PathBuf,
    writer: BufWriter<File>,
    started_at: u64,
    last_event_at: u64,
    event_count: usize,
    cwd: String,
    project_root: String,
    /// Current file size in bytes (tracked for size-based rotation).
    current_size: u64,
    /// Index of the most recent rotated segment (0 before the first rotation).
    /// The active file itself is always segment 0 on disk.
    segment_index: u32,
}

/// Compression worker state.
#[derive(Debug)]
struct CompressionWorker {
    storage_root: PathBuf,
    config: RotationSection,
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
    handle: Option<tokio::task::JoinHandle<()>>,
}

impl CompressionWorker {
    fn new(storage_root: PathBuf, config: RotationSection) -> Self {
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let storage_root_clone = storage_root.clone();
        let config_clone = config.clone();

        let handle = tokio::spawn(async move {
            Self::run_worker(storage_root_clone, config_clone, shutdown_rx).await;
        });

        Self {
            storage_root,
            config,
            shutdown_tx: Some(shutdown_tx),
            handle: Some(handle),
        }
    }

    async fn run_worker(
        storage_root: PathBuf,
        config: RotationSection,
        mut shutdown_rx: tokio::sync::oneshot::Receiver<()>,
    ) {
        let interval_sec = config.background_worker_interval_sec.unwrap_or(1800);
        let mut interval = tokio::time::interval(Duration::from_secs(interval_sec));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        // Initial run after a short delay
        tokio::time::sleep(Duration::from_secs(5)).await;
        Self::compress_eligible_segments(&storage_root, &config).await;

        loop {
            tokio::select! {
                _ = interval.tick() => {
                    Self::compress_eligible_segments(&storage_root, &config).await;
                }
                _ = &mut shutdown_rx => {
                    break;
                }
            }
        }
    }

    async fn compress_eligible_segments(storage_root: &Path, config: &RotationSection) {
        if config.compress_after_rotation.unwrap_or(true) {
            Self::compress_rotated_segments(storage_root, config).await;
        }
        Self::cleanup_old_segments(storage_root, config).await;
    }

    async fn compress_rotated_segments(storage_root: &Path, config: &RotationSection) {
        let entries = match fs::read_dir(storage_root) {
            Ok(e) => e,
            Err(_) => return,
        };

        for entry in entries.flatten() {
            let path = entry.path();
            let filename = match path.file_name().and_then(|s| s.to_str()) {
                Some(s) => s,
                None => continue,
            };

            // Only uncompressed rotated segments (session-id.N.jsonl). The active
            // segment (session-id.jsonl) and .gz/.zst files never match.
            if !Self::is_rotated_segment(filename) {
                continue;
            }

            // Try to acquire exclusive lock to prevent concurrent access
            if let Ok(file) = File::open(&path) {
                if file.try_lock().is_err() {
                    // File is locked by another process (active writer), skip
                    continue;
                }
                // We have the lock, compress now
                drop(file);
                if let Err(e) = Self::compress_segment(&path, config).await {
                    eprintln!("Failed to compress segment {}: {}", path.display(), e);
                }
            }
        }
    }

    fn is_rotated_segment(filename: &str) -> bool {
        // Matches session-{id}.N.jsonl where N >= 1
        if let Some(stem) = filename.strip_suffix(".jsonl")
            && let Some(last_dot) = stem.rfind('.')
        {
            let suffix = &stem[last_dot + 1..];
            if let Ok(idx) = suffix.parse::<u32>() {
                return idx >= 1;
            }
        }
        false
    }

    async fn compress_segment(
        path: &Path,
        config: &RotationSection,
    ) -> Result<PathBuf, SessionError> {
        let data = fs::read(path).map_err(|source| SessionError::ReadLog {
            path: path.to_path_buf(),
            source,
        })?;

        // New segments are always gzip; "zstd" is a deprecated alias (see
        // `RotationSection::deprecation_warnings`). Existing `.zst` segments
        // remain readable.
        let compression = config.compression.as_deref().unwrap_or("gzip");
        if !matches!(compression, "gzip" | "zstd") {
            return Err(SessionError::Compression {
                message: format!("unknown compression algorithm: {compression}"),
            });
        }
        let compressed_data = {
            use flate2::Compression;
            use flate2::write::GzEncoder;
            let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
            encoder
                .write_all(&data)
                .map_err(|e| SessionError::Compression {
                    message: format!("gzip write failed: {e}"),
                })?;
            encoder.finish().map_err(|e| SessionError::Compression {
                message: format!("gzip finish failed: {e}"),
            })?
        };

        let compressed_path = path.with_extension("jsonl.gz");

        crate::tool::builtin::fsio::atomic_write(&compressed_path, &compressed_data).map_err(
            |source| SessionError::WriteLog {
                path: compressed_path.clone(),
                source,
            },
        )?;

        // Remove original after successful compression
        fs::remove_file(path).map_err(|source| SessionError::WriteLog {
            path: path.to_path_buf(),
            source,
        })?;

        Ok(compressed_path)
    }

    async fn cleanup_old_segments(storage_root: &Path, config: &RotationSection) {
        let keep_segments = config.keep_rotated_segments.unwrap_or(20);
        let max_age_days = config.max_age_days.unwrap_or(30);
        let max_age = Duration::from_secs(max_age_days * 24 * 60 * 60);

        // Group segments by session ID
        let mut segments_by_session: std::collections::HashMap<String, Vec<PathBuf>> =
            std::collections::HashMap::new();

        let entries = match fs::read_dir(storage_root) {
            Ok(e) => e,
            Err(_) => return,
        };

        for entry in entries.flatten() {
            let path = entry.path();
            let filename = match path.file_name().and_then(|s| s.to_str()) {
                Some(s) => s,
                None => continue,
            };

            // Extract session ID and segment index; the active segment has none
            if let Some((session_id, segment_idx)) = Self::parse_segment_filename(filename)
                && segment_idx >= 1
            {
                segments_by_session
                    .entry(session_id)
                    .or_default()
                    .push(path);
            }
        }

        // Clean up each session's segments
        for (_session_id, mut paths) in segments_by_session {
            // Sort by segment index (newest first)
            paths.sort_by(|a, b| {
                let idx_a =
                    Self::parse_segment_filename(a.file_name().unwrap().to_string_lossy().as_ref())
                        .map(|(_, idx)| idx)
                        .unwrap_or(0);
                let idx_b =
                    Self::parse_segment_filename(b.file_name().unwrap().to_string_lossy().as_ref())
                        .map(|(_, idx)| idx)
                        .unwrap_or(0);
                idx_b.cmp(&idx_a)
            });

            // Keep only the most recent `keep_segments`
            if keep_segments > 0 && paths.len() > keep_segments {
                for path in paths.drain(keep_segments..) {
                    let _ = fs::remove_file(&path);
                }
            }

            // Also remove segments older than max_age_days
            for path in paths {
                if let Ok(metadata) = fs::metadata(&path)
                    && let Ok(modified) = metadata.modified()
                    && modified.elapsed().unwrap_or(Duration::ZERO) > max_age
                {
                    let _ = fs::remove_file(&path);
                }
            }
        }
    }

    fn parse_segment_filename(filename: &str) -> Option<(String, u32)> {
        // session-{id}.N.jsonl or session-{id}.N.jsonl.zst
        let base = filename.strip_suffix(".zst").unwrap_or(filename);
        let base = base.strip_suffix(".gz").unwrap_or(base);

        if let Some(stem) = base.strip_suffix(".jsonl")
            && let Some(last_dot) = stem.rfind('.')
        {
            let session_id = stem[..last_dot].to_string();
            let suffix = &stem[last_dot + 1..];
            if let Ok(idx) = suffix.parse::<u32>() {
                return Some((session_id, idx));
            }
        }
        None
    }
}

impl Drop for CompressionWorker {
    fn drop(&mut self) {
        // Use take() to move out the sender
        if let Some(shutdown_tx) = self.shutdown_tx.take() {
            let _ = shutdown_tx.send(());
        }
        if let Some(handle) = self.handle.take() {
            // Don't await in drop, just detach
            handle.abort();
        }
    }
}

/// The folder that holds every project's session folder: `OKEANOS_SESSIONS_DIR` when it is
/// set, else `<user data dir>/okeanos/sessions`. `None` when neither is available.
pub fn sessions_base_dir() -> Option<PathBuf> {
    std::env::var_os("OKEANOS_SESSIONS_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::data_dir().map(|dir| dir.join("okeanos").join("sessions")))
}

/// The per-user folder for a project's sessions:
/// `<sessions base dir>/<project name>-<hash>/`. The hash comes from the canonical project
/// path, so two folders with the same name never share sessions and the repository itself
/// stays free of transcripts. Without a base directory it falls back to
/// [`legacy_storage_root`].
pub fn session_storage_root(project_root: &Path) -> PathBuf {
    let Some(base) = sessions_base_dir() else {
        return legacy_storage_root(project_root);
    };
    let canonical = fs::canonicalize(project_root).unwrap_or_else(|_| project_root.to_path_buf());
    let digest = Sha256::digest(canonical.to_string_lossy().as_bytes());
    let hash: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    let name: String = canonical
        .file_name()
        .map(|n| {
            n.to_string_lossy()
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    base.join(format!("{name}-{hash}"))
}

/// The project-local folder sessions were written to before they moved to the user data
/// directory. It is still read, never written, so older sessions keep resuming.
pub fn legacy_storage_root(project_root: &Path) -> PathBuf {
    project_root.join(".okeanos").join("sessions")
}

/// A session continued by [`SessionManager::resume_session`].
#[derive(Debug)]
pub struct ResumedSession {
    /// Id of the new session, which now is the active one.
    pub id: String,
    /// The earlier session's events, oldest first.
    pub events: Vec<Event>,
    /// Corrupted lines skipped while reading the earlier log.
    pub warnings: Vec<String>,
}

/// Events that are not written to the log: live tool output is ephemeral (`tool_result` has
/// the final output) and so are streaming deltas (the final `Message` has the full text).
fn is_ephemeral(event: &Event) -> bool {
    if let Event::SubAgentEvent(child) = event {
        return is_ephemeral(&child.event);
    }
    matches!(
        event,
        Event::ToolOutput(_) | Event::Token(_) | Event::Thinking(_) | Event::Diff(_)
    )
}

/// Manages session storage and logging.
#[derive(Debug)]
pub struct SessionManager {
    /// Folder new sessions are written to (see [`session_storage_root`]).
    storage_root: PathBuf,
    /// Pre-move project-local folder, read for sessions that were written there. `None` when
    /// it is the same folder as `storage_root`.
    legacy_root: Option<PathBuf>,
    /// Current session writer (if a session is active).
    current_session: Option<ActiveSession>,
    /// Rotation configuration.
    rotation_config: Option<RotationSection>,
    /// Compression worker (runs in background).
    compression_worker: Option<Arc<Mutex<CompressionWorker>>>,
}

impl SessionManager {
    /// Create a new session manager for a project.
    ///
    /// Sessions are stored under [`session_storage_root`]; the project-local folder is read
    /// too, for sessions written before the move.
    pub fn new(project_root: &Path) -> Result<Self, SessionError> {
        Self::new_with_config(project_root, None)
    }

    /// Create a new session manager with rotation configuration.
    pub fn new_with_config(
        project_root: &Path,
        rotation_config: Option<RotationSection>,
    ) -> Result<Self, SessionError> {
        Self::open(
            session_storage_root(project_root),
            Some(legacy_storage_root(project_root)),
            rotation_config,
        )
    }

    /// A manager whose sessions live exactly in `storage_root` and nowhere else. Used by
    /// tests, which must not write under the user's data directory.
    pub fn with_storage_root(
        storage_root: PathBuf,
        rotation_config: Option<RotationSection>,
    ) -> Result<Self, SessionError> {
        Self::open(storage_root, None, rotation_config)
    }

    fn open(
        storage_root: PathBuf,
        legacy_root: Option<PathBuf>,
        rotation_config: Option<RotationSection>,
    ) -> Result<Self, SessionError> {
        fs::create_dir_all(&storage_root).map_err(|source| SessionError::CreateDir {
            path: storage_root.clone(),
            source,
        })?;

        let legacy_root = legacy_root.filter(|legacy| *legacy != storage_root);
        let mut manager = Self {
            storage_root,
            legacy_root,
            current_session: None,
            rotation_config: rotation_config.clone(),
            compression_worker: None,
        };

        // Start compression worker if rotation is enabled
        if rotation_config
            .as_ref()
            .map(|c| c.enabled.unwrap_or(true))
            .unwrap_or(false)
        {
            let rotation_config = rotation_config.unwrap();
            for warning in rotation_config.deprecation_warnings() {
                tracing::warn!("{warning}");
            }
            let worker = CompressionWorker::new(manager.storage_root.clone(), rotation_config);
            manager.compression_worker = Some(Arc::new(Mutex::new(worker)));
        }

        Ok(manager)
    }

    /// Start a new session and return its ID.
    pub fn start_session(
        &mut self,
        cwd: &Path,
        project_root: &Path,
    ) -> Result<String, SessionError> {
        let id = generate_session_id();
        let path = self.storage_root.join(format!("{}.jsonl", id));

        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&path)
            .map_err(|source| SessionError::OpenLog {
                path: path.clone(),
                source,
            })?;

        let mut writer = BufWriter::new(file);

        let started_at = current_timestamp();
        let header = SessionHeader {
            id: id.clone(),
            cwd: cwd.display().to_string(),
            format_version: SESSION_FORMAT_VERSION,
            started_at,
            project_root: project_root.display().to_string(),
            segment_index: 0,
            parent_segment: None,
            is_compressed: false,
        };

        let header_line = serde_json::to_string(&header)
            .map_err(|source| SessionError::SerializeEvent { source })?;
        writer
            .write_all(header_line.as_bytes())
            .map_err(|source| SessionError::WriteLog {
                path: path.clone(),
                source,
            })?;
        writer
            .write_all(b"\n")
            .map_err(|source| SessionError::WriteLog {
                path: path.clone(),
                source,
            })?;
        writer.flush().map_err(|source| SessionError::WriteLog {
            path: path.clone(),
            source,
        })?;

        let header_len = header_line.len() as u64 + 1; // +1 for newline

        let session = ActiveSession {
            id: id.clone(),
            path: path.clone(),
            writer,
            started_at,
            last_event_at: started_at,
            event_count: 0,
            cwd: cwd.display().to_string(),
            project_root: project_root.display().to_string(),
            current_size: header_len,
            segment_index: 0,
        };

        self.current_session = Some(session);
        Ok(id)
    }

    /// Append an event to the current session log.
    /// Returns true if rotation occurred.
    pub fn log_event(&mut self, event: Event) -> Result<bool, SessionError> {
        // Live tool output is ephemeral; `tool_result` carries the final output.
        // Streaming deltas are ephemeral too: the final `Message` carries the
        // full text and thinking, so persisting each chunk only costs a write
        // and a flush per token.
        if is_ephemeral(&event) {
            return Ok(false);
        }

        // Check if we should rotate on compaction boundary (before borrowing session)
        let should_rotate_compaction = matches!(&event, Event::Compaction(_))
            && self
                .rotation_config
                .as_ref()
                .map(|c| c.rotate_on_compaction.unwrap_or(true))
                .unwrap_or(false);

        // Check size-based rotation (need to borrow session for current_size)
        let should_rotate_size = {
            let Some(session) = &self.current_session else {
                return Ok(false); // No active session, silently ignore
            };
            let max_size_mb = self
                .rotation_config
                .as_ref()
                .and_then(|c| c.max_file_size_mb)
                .unwrap_or(50);
            let max_size_bytes = max_size_mb * 1_048_576;
            session.current_size >= max_size_bytes
        };

        if should_rotate_compaction || should_rotate_size {
            self.rotate_session()?;
        }

        self.append_entry(
            &SessionEntry {
                ts: current_timestamp(),
                event,
            },
            true,
        )?;

        Ok(should_rotate_compaction || should_rotate_size)
    }

    /// Write one entry to the active segment. Without an active session it is ignored.
    /// `flush` is for live logging (crash safety); a bulk copy flushes once at its end.
    fn append_entry(&mut self, entry: &SessionEntry, flush: bool) -> Result<(), SessionError> {
        let Some(session) = &mut self.current_session else {
            return Ok(());
        };

        let line = serde_json::to_string(entry)
            .map_err(|source| SessionError::SerializeEvent { source })?;
        let line = if crate::observability::redact::enabled() {
            crate::observability::redact::scrub(&line).into_owned()
        } else {
            line
        };

        session
            .writer
            .write_all(line.as_bytes())
            .map_err(|source| SessionError::WriteLog {
                path: session.path.clone(),
                source,
            })?;
        session
            .writer
            .write_all(b"\n")
            .map_err(|source| SessionError::WriteLog {
                path: session.path.clone(),
                source,
            })?;

        // Flush to ensure data is persisted (important for rotation and crash safety)
        if flush {
            session
                .writer
                .flush()
                .map_err(|source| SessionError::WriteLog {
                    path: session.path.clone(),
                    source,
                })?;
        }

        session.current_size += line.len() as u64 + 1; // +1 for newline
        session.last_event_at = entry.ts;
        session.event_count += 1;
        Ok(())
    }

    /// Continue an earlier session in a new one (`--resume`, `/sessions`).
    ///
    /// The new session starts with a copy of the earlier session's events, timestamps kept, so
    /// its log stands alone: resuming it later restores the whole conversation, not only what
    /// happened since. The earlier log is left untouched. On failure the partial copy is
    /// deleted and the session that was active stays active.
    pub fn resume_session(
        &mut self,
        session_id: &str,
        cwd: &Path,
        project_root: &Path,
    ) -> Result<ResumedSession, SessionError> {
        let (_, entries, warnings) = self.load_session_entries(session_id)?;
        let previous = self.current_session.take();
        let copied = self
            .start_session(cwd, project_root)
            .and_then(|id| self.copy_entries(&entries).map(|()| id));
        match copied {
            Ok(id) => {
                if let Some(mut previous) = previous {
                    // Dropping it would flush too; do it here so a failure is not lost.
                    previous
                        .writer
                        .flush()
                        .map_err(|source| SessionError::WriteLog {
                            path: previous.path.clone(),
                            source,
                        })?;
                }
                Ok(ResumedSession {
                    id,
                    events: entries.into_iter().map(|entry| entry.event).collect(),
                    warnings,
                })
            }
            Err(error) => {
                if let Some(partial) = self.current_session.take() {
                    drop(partial.writer);
                    let _ = fs::remove_file(&partial.path);
                }
                self.current_session = previous;
                Err(error)
            }
        }
    }

    fn copy_entries(&mut self, entries: &[SessionEntry]) -> Result<(), SessionError> {
        for entry in entries.iter().filter(|entry| !is_ephemeral(&entry.event)) {
            self.append_entry(entry, false)?;
        }
        self.flush()
    }
    /// Rotate the current session to a new segment file.
    fn rotate_session(&mut self) -> Result<(), SessionError> {
        let Some(mut session) = self.current_session.take() else {
            return Ok(());
        };

        // Flush current writer
        session
            .writer
            .flush()
            .map_err(|source| SessionError::WriteLog {
                path: session.path.clone(),
                source,
            })?;

        // Next free segment name: session-{id}.N.jsonl. A rename would replace an
        // existing segment, so skip any index already on disk, compressed or not.
        let stem = session
            .path
            .file_stem()
            .unwrap()
            .to_string_lossy()
            .to_string();
        let mut new_segment_index = session.segment_index + 1;
        let new_path = loop {
            let candidate = session
                .path
                .with_file_name(format!("{stem}.{new_segment_index}.jsonl"));
            let taken = ["", ".gz", ".zst"].iter().any(|ext| {
                let mut name = candidate.as_os_str().to_owned();
                name.push(ext);
                Path::new(&name).exists()
            });
            if !taken {
                break candidate;
            }
            new_segment_index += 1;
        };

        // Rename current file to segment file
        fs::rename(&session.path, &new_path).map_err(|source| SessionError::WriteLog {
            path: new_path.clone(),
            source,
        })?;

        // Create new active segment file
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&session.path)
            .map_err(|source| SessionError::OpenLog {
                path: session.path.clone(),
                source,
            })?;

        let mut writer = BufWriter::new(file);

        // Write header for new active segment
        let header = SessionHeader {
            id: session.id.clone(),
            cwd: session.cwd.clone(),
            format_version: SESSION_FORMAT_VERSION,
            started_at: session.started_at,
            project_root: session.project_root.clone(),
            segment_index: 0, // Active segment is always 0
            parent_segment: Some(new_path.file_name().unwrap().to_string_lossy().to_string()),
            is_compressed: false,
        };

        let header_line = serde_json::to_string(&header)
            .map_err(|source| SessionError::SerializeEvent { source })?;
        writer
            .write_all(header_line.as_bytes())
            .map_err(|source| SessionError::WriteLog {
                path: session.path.clone(),
                source,
            })?;
        writer
            .write_all(b"\n")
            .map_err(|source| SessionError::WriteLog {
                path: session.path.clone(),
                source,
            })?;
        writer.flush().map_err(|source| SessionError::WriteLog {
            path: session.path.clone(),
            source,
        })?;

        let header_len = header_line.len() as u64 + 1;

        // Update rotated segment's header to mark its segment index
        Self::update_segment_header(
            &new_path,
            new_segment_index,
            Some(
                session
                    .path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .to_string(),
            ),
        )?;

        // Update session to new active segment
        session.path = session.path.clone(); // Same path (active segment)
        session.writer = writer;
        session.current_size = header_len;
        session.segment_index = new_segment_index;
        session.event_count = 0;

        self.current_session = Some(session);
        Ok(())
    }

    /// Update the header of a rotated segment file.
    fn update_segment_header(
        path: &Path,
        segment_index: u32,
        parent_segment: Option<String>,
    ) -> Result<(), SessionError> {
        let file = File::open(path).map_err(|source| SessionError::ReadLog {
            path: path.to_path_buf(),
            source,
        })?;
        let reader = BufReader::new(file);

        let mut lines: Vec<String> =
            reader
                .lines()
                .collect::<Result<_, _>>()
                .map_err(|source| SessionError::ReadLog {
                    path: path.to_path_buf(),
                    source,
                })?;

        if lines.is_empty() {
            return Err(SessionError::InvalidHeader {
                message: "empty segment file".to_string(),
            });
        }

        // Update header
        let mut header: SessionHeader = serde_json::from_str(&lines[0])
            .map_err(|source| SessionError::ParseEvent { source })?;

        header.segment_index = segment_index;
        header.parent_segment = parent_segment;

        lines[0] = serde_json::to_string(&header)
            .map_err(|source| SessionError::SerializeEvent { source })?;

        // Write back
        let content = lines.join("\n") + "\n";
        crate::tool::builtin::fsio::atomic_write(path, content.as_bytes()).map_err(|source| {
            SessionError::WriteLog {
                path: path.to_path_buf(),
                source,
            }
        })?;

        Ok(())
    }

    /// Flush the current session log to disk.
    pub fn flush(&mut self) -> Result<(), SessionError> {
        if let Some(session) = &mut self.current_session {
            session
                .writer
                .flush()
                .map_err(|source| SessionError::WriteLog {
                    path: session.path.clone(),
                    source,
                })?;
        }
        Ok(())
    }

    /// End the current session.
    pub fn end_session(&mut self) -> Result<(), SessionError> {
        if let Some(mut session) = self.current_session.take() {
            session
                .writer
                .flush()
                .map_err(|source| SessionError::WriteLog {
                    path: session.path.clone(),
                    source,
                })?;
        }
        Ok(())
    }

    /// Get the current session ID, if any.
    pub fn current_session_id(&self) -> Option<&str> {
        self.current_session.as_ref().map(|s| s.id.as_str())
    }

    /// List all sessions in the project.
    /// The folders this project's sessions are read from: the current one, then the
    /// project-local folder from before the move, when it exists.
    fn read_roots(&self) -> Vec<PathBuf> {
        let mut roots = vec![self.storage_root.clone()];
        if let Some(legacy) = self.legacy_root.as_ref().filter(|legacy| legacy.is_dir()) {
            roots.push(legacy.clone());
        }
        roots
    }

    pub fn list_sessions(&self) -> Result<Vec<SessionInfo>, SessionError> {
        let mut sessions = Vec::new();

        for root in self.read_roots() {
            for entry in fs::read_dir(&root).map_err(|source| SessionError::ReadLog {
                path: root.clone(),
                source,
            })? {
                let entry = entry.map_err(|source| SessionError::ReadLog {
                    path: root.clone(),
                    source,
                })?;
                let path = entry.path();

                // Only list active segments (segment_index == 0)
                if path.extension().and_then(|s| s.to_str()) == Some("jsonl")
                    && !Self::is_rotated_segment_name(
                        path.file_name().and_then(|s| s.to_str()).unwrap_or(""),
                    )
                    && let Some(info) = self.read_session_info(&path)?
                {
                    sessions.push(info);
                }
            }
        }

        // Sort by start time, newest first
        sessions.sort_by_key(|a| std::cmp::Reverse(a.started_at));
        Ok(sessions)
    }

    fn is_rotated_segment_name(filename: &str) -> bool {
        if let Some(stem) = filename.strip_suffix(".jsonl")
            && let Some(last_dot) = stem.rfind('.')
        {
            let suffix = &stem[last_dot + 1..];
            if let Ok(idx) = suffix.parse::<u32>() {
                return idx >= 1;
            }
        }
        false
    }

    /// Read session metadata without loading full log.
    fn read_session_info(&self, path: &Path) -> Result<Option<SessionInfo>, SessionError> {
        let file = File::open(path).map_err(|source| SessionError::ReadLog {
            path: path.to_path_buf(),
            source,
        })?;
        let reader = BufReader::new(file);

        let mut lines = reader.lines();
        let header_line = match lines.next() {
            Some(Ok(line)) => line,
            Some(Err(e)) => {
                return Err(SessionError::ReadLog {
                    path: path.to_path_buf(),
                    source: e,
                });
            }
            None => return Ok(None), // Empty file
        };

        let header: SessionHeader = serde_json::from_str(&header_line)
            .map_err(|source| SessionError::ParseEvent { source })?;

        if header.format_version != SESSION_FORMAT_VERSION {
            return Err(SessionError::InvalidHeader {
                message: format!(
                    "unsupported format version: {} (expected {})",
                    header.format_version, SESSION_FORMAT_VERSION
                ),
            });
        }

        // Only include active segments (segment_index == 0)
        if header.segment_index != 0 {
            return Ok(None);
        }

        let mut event_count = 0;
        let mut last_event_at = header.started_at;
        let mut preview = String::new();

        for line in lines.map_while(Result::ok) {
            if !line.trim().is_empty() {
                event_count += 1;
                if let Ok(entry) = serde_json::from_str::<SessionEntry>(&line) {
                    last_event_at = entry.ts;
                    if preview.is_empty()
                        && let Event::Message(msg) = &entry.event
                        && msg.role == MessageRole::User
                    {
                        preview = crate::session::header::preview_of(&msg.content);
                    }
                }
            }
        }

        Ok(Some(SessionInfo {
            id: header.id,
            cwd: header.cwd,
            project_root: header.project_root,
            started_at: header.started_at,
            last_event_at,
            event_count,
            preview,
        }))
    }

    /// Load a session by ID for resume, including all rotated segments.
    ///
    /// Returns the session header, all valid events (oldest first), and any corrupted line warnings.
    pub fn load_session(
        &self,
        session_id: &str,
    ) -> Result<(SessionHeader, Vec<Event>, Vec<String>), SessionError> {
        // Find all segments for this session
        let segments = self.find_session_segments(session_id)?;

        if segments.is_empty() {
            return Err(SessionError::NotFound {
                id: session_id.to_string(),
            });
        }

        // Load events from all segments in order (oldest first)
        let mut all_events = Vec::new();
        let mut all_warnings = Vec::new();
        let mut header = None;

        for (segment_index, segment_path) in segments {
            let (seg_header, events, warnings) = self.load_segment(&segment_path, segment_index)?;
            if header.is_none() || segment_index == 0 {
                header = Some(seg_header);
            }
            all_events.extend(events);
            all_warnings.extend(warnings);
        }

        Ok((header.unwrap(), all_events, all_warnings))
    }

    /// Find all segments for a session, sorted by segment index (oldest first).
    fn find_session_segments(&self, session_id: &str) -> Result<Vec<(u32, PathBuf)>, SessionError> {
        let mut segments = Vec::new();
        let prefix = format!("{session_id}.");

        for root in self.read_roots() {
            for entry in fs::read_dir(&root).map_err(|source| SessionError::ReadLog {
                path: root.clone(),
                source,
            })? {
                let entry = entry.map_err(|source| SessionError::ReadLog {
                    path: root.clone(),
                    source,
                })?;
                let path = entry.path();
                let filename = match path.file_name().and_then(|s| s.to_str()) {
                    Some(s) => s,
                    None => continue,
                };

                // Check for active segment
                if filename == format!("{session_id}.jsonl") {
                    segments.push((0, path));
                    continue;
                }

                // Check for rotated segments: session-id.N.jsonl or .jsonl.zst/.gz
                if filename.starts_with(&prefix)
                    && let Some((_, idx)) = Self::parse_segment_filename(filename)
                {
                    segments.push((idx, path));
                }
            }
        }

        // Oldest first: rotated segments by index, then the active segment (0).
        segments.sort_by_key(|(idx, _)| if *idx == 0 { u32::MAX } else { *idx });
        Ok(segments)
    }

    fn parse_segment_filename(filename: &str) -> Option<(String, u32)> {
        // session-{id}.N.jsonl or session-{id}.N.jsonl.zst
        let base = filename.strip_suffix(".zst").unwrap_or(filename);
        let base = base.strip_suffix(".gz").unwrap_or(base);

        if let Some(stem) = base.strip_suffix(".jsonl")
            && let Some(last_dot) = stem.rfind('.')
        {
            let session_id = stem[..last_dot].to_string();
            let suffix = &stem[last_dot + 1..];
            if let Ok(idx) = suffix.parse::<u32>() {
                return Some((session_id, idx));
            }
        }
        None
    }

    /// Load a single segment (handles both plain and compressed).
    fn load_segment(
        &self,
        path: &Path,
        segment_index: u32,
    ) -> Result<(SessionHeader, Vec<Event>, Vec<String>), SessionError> {
        let (header, entries, warnings) = self.load_segment_entries(path, segment_index)?;
        Ok((
            header,
            entries.into_iter().map(|e| e.event).collect(),
            warnings,
        ))
    }

    /// Like [`load_session`](Self::load_session) but keeps each event's timestamp.
    pub fn load_session_entries(
        &self,
        session_id: &str,
    ) -> Result<(SessionHeader, Vec<SessionEntry>, Vec<String>), SessionError> {
        let segments = self.find_session_segments(session_id)?;
        if segments.is_empty() {
            return Err(SessionError::NotFound {
                id: session_id.to_string(),
            });
        }
        let mut entries = Vec::new();
        let mut warnings = Vec::new();
        let mut header = None;
        for (segment_index, path) in segments {
            let (seg_header, seg_entries, seg_warnings) =
                self.load_segment_entries(&path, segment_index)?;
            if header.is_none() || segment_index == 0 {
                header = Some(seg_header);
            }
            entries.extend(seg_entries);
            warnings.extend(seg_warnings);
        }
        Ok((header.unwrap(), entries, warnings))
    }

    fn load_segment_entries(
        &self,
        path: &Path,
        segment_index: u32,
    ) -> Result<(SessionHeader, Vec<SessionEntry>, Vec<String>), SessionError> {
        let is_compressed = path.extension().and_then(|s| s.to_str()) == Some("zst")
            || path.extension().and_then(|s| s.to_str()) == Some("gz");

        let data = if is_compressed {
            let compressed_data = fs::read(path).map_err(|source| SessionError::ReadLog {
                path: path.to_path_buf(),
                source,
            })?;
            let extension = path.extension().and_then(|s| s.to_str()).unwrap_or("");
            match extension {
                "zst" => {
                    return Err(SessionError::Decompression {
                        message: format!(
                            "{} is zstd-compressed, which okeanos no longer reads; \
                             decompress it with `zstd -d` and rename the result to drop the .zst suffix",
                            path.display()
                        ),
                    });
                }
                "gz" => {
                    use flate2::read::GzDecoder;
                    let mut decoder = GzDecoder::new(&compressed_data[..]);
                    let mut decompressed = Vec::new();
                    std::io::copy(&mut decoder, &mut decompressed).map_err(|e| {
                        SessionError::Decompression {
                            message: format!("gzip decompression failed: {e}"),
                        }
                    })?;
                    decompressed
                }
                _ => {
                    return Err(SessionError::Decompression {
                        message: format!("unknown compression format: {extension}"),
                    });
                }
            }
        } else {
            fs::read(path).map_err(|source| SessionError::ReadLog {
                path: path.to_path_buf(),
                source,
            })?
        };

        let content = String::from_utf8(data).map_err(|e| SessionError::ParseEvent {
            source: serde_json::Error::io(std::io::Error::new(std::io::ErrorKind::InvalidData, e)),
        })?;

        let mut lines = content.lines();
        let header_line = match lines.next() {
            Some(line) => line,
            None => {
                return Err(SessionError::InvalidHeader {
                    message: "empty segment file".to_string(),
                });
            }
        };

        let header: SessionHeader = serde_json::from_str(header_line)
            .map_err(|source| SessionError::ParseEvent { source })?;

        if header.format_version != SESSION_FORMAT_VERSION {
            return Err(SessionError::InvalidHeader {
                message: format!(
                    "unsupported format version: {} (expected {})",
                    header.format_version, SESSION_FORMAT_VERSION
                ),
            });
        }

        // Read events with corrupted line tolerance
        let mut events = Vec::new();
        let mut warnings = Vec::new();
        let mut line_num = 1; // Header is line 1

        for line in lines {
            line_num += 1;
            if line.trim().is_empty() {
                continue;
            }

            match serde_json::from_str::<SessionEntry>(line) {
                Ok(entry) => events.push(entry),
                Err(e) => {
                    warnings.push(format!(
                        "segment {} line {}: corrupted entry skipped: {}",
                        segment_index, line_num, e
                    ));
                }
            }
        }

        Ok((header, events, warnings))
    }

    /// Get the storage root path.
    pub fn storage_root(&self) -> &Path {
        &self.storage_root
    }

    /// Run one compression and cleanup pass now, as the background worker does.
    pub async fn trigger_compression(&self) -> Result<(), SessionError> {
        if let Some(worker) = &self.compression_worker {
            let worker = worker.lock().await;
            let storage_root = worker.storage_root.clone();
            let config = worker.config.clone();
            drop(worker);
            CompressionWorker::compress_eligible_segments(&storage_root, &config).await;
        }
        Ok(())
    }

    /// Manually rotate the current session to a new segment.
    pub fn rotate(&mut self) -> Result<(), SessionError> {
        self.rotate_session()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::RotationSection;
    use crate::events::{Event, Message, MessageRole};
    use tempfile::tempdir;

    #[test]
    fn sessions_live_outside_the_project_and_legacy_ones_still_resume() {
        let dir = tempdir().unwrap();
        let project = dir.path().join("proj");
        let other = dir.path().join("other");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&other).unwrap();

        // Only paths are computed here, so nothing is created under the user data directory.
        let root = session_storage_root(&project);
        assert!(!root.starts_with(&project), "{}", root.display());
        assert_eq!(root, session_storage_root(&project), "stable per project");
        assert_ne!(root, session_storage_root(&other), "separate per project");
        assert_eq!(
            legacy_storage_root(&project),
            project.join(".okeanos").join("sessions")
        );

        // A session written before the move is still found in the project folder.
        let legacy = legacy_storage_root(&project);
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join("old-1.jsonl"), "").unwrap();
        let new_root = dir.path().join("new");
        fs::create_dir_all(&new_root).unwrap();
        let manager = SessionManager {
            storage_root: new_root,
            legacy_root: Some(legacy),
            current_session: None,
            rotation_config: None,
            compression_worker: None,
        };
        assert_eq!(manager.read_roots().len(), 2);
        let segments = manager.find_session_segments("old-1").unwrap();
        assert_eq!(segments.len(), 1, "{segments:?}");
    }

    fn create_test_config() -> RotationSection {
        RotationSection {
            enabled: Some(true),
            rotate_on_compaction: Some(true),
            max_file_size_mb: Some(1), // 1 MB for testing
            compress_after_rotation: Some(true),
            compression: Some("gzip".to_string()),
            zstd_level: None,
            zstd_long_distance_matching: None,
            max_age_days: Some(30),
            keep_rotated_segments: Some(5),
            background_worker_interval_sec: Some(1800),
        }
    }

    fn user_message(content: String) -> Event {
        Event::Message(Message {
            role: MessageRole::User,
            content,
            tool_calls: None,
            tool_call_id: None,
            ts: 0,
            thinking: None,
            extras: Default::default(),
        })
    }

    fn message_contents(events: &[Event]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                Event::Message(m) => Some(m.content.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn sessions_list_carries_the_first_prompt_as_preview() {
        let dir = tempdir().unwrap();
        let mut manager =
            SessionManager::with_storage_root(dir.path().join("sessions"), None).unwrap();
        manager.start_session(dir.path(), dir.path()).unwrap();
        manager
            .log_event(user_message("  Fix   the\nparser bug  ".to_string()))
            .unwrap();
        manager
            .log_event(user_message("a later prompt".to_string()))
            .unwrap();
        manager.end_session().unwrap();
        let empty_id = manager.start_session(dir.path(), dir.path()).unwrap();
        manager.end_session().unwrap();
        let long_id = manager.start_session(dir.path(), dir.path()).unwrap();
        manager.log_event(user_message("x".repeat(500))).unwrap();
        manager.end_session().unwrap();

        let sessions = manager.list_sessions().unwrap();
        let by_id = |id: &str| sessions.iter().find(|s| s.id == id).unwrap();
        assert_eq!(
            sessions
                .iter()
                .filter(|s| s.preview == "Fix the parser bug")
                .count(),
            1,
            "the first prompt, on one line: {sessions:?}"
        );
        assert_eq!(by_id(&empty_id).preview, "", "no user prompt, no preview");
        let long = &by_id(&long_id).preview;
        assert_eq!(long.chars().count(), crate::session::header::PREVIEW_CHARS);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn a_resumed_session_is_self_contained() {
        let dir = tempdir().unwrap();
        let mut manager =
            SessionManager::with_storage_root(dir.path().join("sessions"), None).unwrap();
        let first = manager.start_session(dir.path(), dir.path()).unwrap();
        manager.log_event(user_message("q1".into())).unwrap();
        manager.log_event(user_message("a1".into())).unwrap();
        let (_, original, _) = manager.load_session_entries(&first).unwrap();
        std::thread::sleep(Duration::from_millis(5));

        let second = manager
            .resume_session(&first, dir.path(), dir.path())
            .unwrap();
        assert_ne!(second.id, first);
        assert_eq!(manager.current_session_id(), Some(second.id.as_str()));
        assert_eq!(message_contents(&second.events), ["q1", "a1"]);
        assert!(second.warnings.is_empty());
        manager.log_event(user_message("q2".into())).unwrap();

        // The new log holds the old events with their timestamps, then the new one.
        let (_, copied, _) = manager.load_session_entries(&second.id).unwrap();
        assert_eq!(copied.len(), 3);
        assert_eq!(copied[0].ts, original[0].ts, "timestamps are kept");
        assert_eq!(copied[1].ts, original[1].ts);
        assert!(copied[2].ts > original[1].ts);
        let info = |id: &str| {
            manager
                .list_sessions()
                .unwrap()
                .into_iter()
                .find(|s| s.id == id)
                .unwrap()
        };
        assert_eq!(info(&second.id).event_count, 3);
        assert_eq!(info(&second.id).preview, "q1");

        // The resumed log is untouched, and resuming the continuation brings everything back.
        let (_, earlier, _) = manager.load_session(&first).unwrap();
        assert_eq!(message_contents(&earlier), ["q1", "a1"]);
        let third = manager
            .resume_session(&second.id, dir.path(), dir.path())
            .unwrap();
        assert_eq!(message_contents(&third.events), ["q1", "a1", "q2"]);
    }

    #[test]
    fn a_failed_resume_keeps_the_active_session() {
        let dir = tempdir().unwrap();
        let mut manager =
            SessionManager::with_storage_root(dir.path().join("sessions"), None).unwrap();
        let active = manager.start_session(dir.path(), dir.path()).unwrap();
        manager.log_event(user_message("kept".into())).unwrap();
        let before = fs::read_dir(manager.storage_root()).unwrap().count();

        let error = manager
            .resume_session("no-such-session", dir.path(), dir.path())
            .unwrap_err();
        assert!(matches!(error, SessionError::NotFound { .. }), "{error}");
        assert_eq!(manager.current_session_id(), Some(active.as_str()));
        manager
            .log_event(user_message("still logging".into()))
            .unwrap();
        let (_, events, _) = manager.load_session(&active).unwrap();
        assert_eq!(message_contents(&events), ["kept", "still logging"]);
        assert_eq!(
            fs::read_dir(manager.storage_root()).unwrap().count(),
            before
        );
    }

    #[test]
    fn a_zstd_segment_is_reported_not_skipped() {
        let dir = tempdir().unwrap();
        let manager = SessionManager::with_storage_root(dir.path().join("sessions"), None).unwrap();
        let id = "session-legacy-1";
        fs::write(
            manager.storage_root().join(format!("{id}.1.jsonl.zst")),
            b"not read",
        )
        .unwrap();

        let err = manager.load_session(id).unwrap_err().to_string();
        assert!(
            err.contains("zstd-compressed") && err.contains("zstd -d"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn rotated_segments_are_compressed_as_gzip_and_reload() {
        for compression in [None, Some("gzip"), Some("zstd")] {
            let dir = tempdir().unwrap();
            let root = dir.path().to_path_buf();
            let mut config = create_test_config();
            config.compression = compression.map(str::to_string);
            let mut manager =
                SessionManager::with_storage_root(root.join("sessions"), Some(config.clone()))
                    .unwrap();
            let id = manager.start_session(&root, &root).unwrap();
            for i in 0..3 {
                manager
                    .log_event(user_message(format!("Message {i}")))
                    .unwrap();
            }
            manager.rotate().unwrap();

            let segments = manager.find_session_segments(&id).unwrap();
            let (_, rotated) = segments.iter().find(|(i, _)| *i == 1).unwrap();
            let compressed = CompressionWorker::compress_segment(rotated, &config)
                .await
                .unwrap();
            assert!(
                compressed.to_string_lossy().ends_with(".1.jsonl.gz"),
                "{compression:?} wrote {}",
                compressed.display()
            );
            assert!(!rotated.exists());

            let (_, events, warnings) = manager.load_session(&id).unwrap();
            assert!(warnings.is_empty());
            assert_eq!(
                message_contents(&events),
                ["Message 0", "Message 1", "Message 2"]
            );
        }
    }

    #[tokio::test]
    async fn test_session_rotation_on_compaction() {
        let dir = tempdir().unwrap();
        let project_root = dir.path().to_path_buf();
        let cwd = project_root.clone();

        let mut manager = SessionManager::with_storage_root(
            project_root.join("sessions"),
            Some(create_test_config()),
        )
        .unwrap();

        let session_id = manager.start_session(&cwd, &project_root).unwrap();

        // Log some events
        for i in 0..5 {
            let msg = Message {
                role: MessageRole::User,
                content: format!("Test message {}", i),
                tool_calls: None,
                tool_call_id: None,
                ts: 0,
                thinking: None,
                extras: Default::default(),
            };
            manager.log_event(Event::Message(msg)).unwrap();
        }

        // Trigger compaction (should cause rotation)
        let compaction_event = Event::Compaction(crate::events::CompactionEvent {
            trigger: crate::events::CompactionTrigger::Manual,
            strategy: crate::events::CompactionStrategy::Basic,
            tokens_before: 1000,
            tokens_after: 500,
            messages_removed: 2,
            turns_summarized: 1,
            native_provider: None,
            summary: "Test compaction".to_string(),
            ts: 0,
        });
        manager.log_event(compaction_event).unwrap();

        // Verify rotation occurred - there should be a rotated segment
        let segments = manager.find_session_segments(&session_id).unwrap();
        assert!(
            segments.len() >= 2,
            "Expected at least 2 segments after rotation, got {}",
            segments.len()
        );

        // Load session should work across segments
        let (header, events, warnings) = manager.load_session(&session_id).unwrap();
        assert_eq!(header.id, session_id);
        assert!(events.len() >= 6); // 5 messages + 1 compaction event
        assert!(warnings.is_empty());
    }

    #[tokio::test]
    async fn test_session_manual_rotation() {
        let dir = tempdir().unwrap();
        let project_root = dir.path().to_path_buf();
        let cwd = project_root.clone();

        let mut manager = SessionManager::with_storage_root(
            project_root.join("sessions"),
            Some(create_test_config()),
        )
        .unwrap();

        let session_id = manager.start_session(&cwd, &project_root).unwrap();

        // Log some events
        for i in 0..3 {
            let msg = Message {
                role: MessageRole::User,
                content: format!("Test message {}", i),
                tool_calls: None,
                tool_call_id: None,
                ts: 0,
                thinking: None,
                extras: Default::default(),
            };
            manager.log_event(Event::Message(msg)).unwrap();
        }

        // Manual rotation
        manager.rotate().unwrap();

        // Verify rotation occurred
        let segments = manager.find_session_segments(&session_id).unwrap();
        assert!(
            segments.len() >= 2,
            "Expected at least 2 segments after manual rotation"
        );

        // Load session should work across segments
        let (header, events, warnings) = manager.load_session(&session_id).unwrap();
        assert_eq!(header.id, session_id);
        assert!(events.len() >= 3);
        assert!(warnings.is_empty());
    }

    #[tokio::test]
    async fn test_session_load_across_compressed_segments() {
        let dir = tempdir().unwrap();
        let project_root = dir.path().to_path_buf();
        let cwd = project_root.clone();

        let mut config = create_test_config();
        config.compress_after_rotation = Some(true);

        let mut manager =
            SessionManager::with_storage_root(project_root.join("sessions"), Some(config)).unwrap();

        let session_id = manager.start_session(&cwd, &project_root).unwrap();

        // Log some events
        for i in 0..3 {
            let msg = Message {
                role: MessageRole::User,
                content: format!("Test message {}", i),
                tool_calls: None,
                tool_call_id: None,
                ts: 0,
                thinking: None,
                extras: Default::default(),
            };
            manager.log_event(Event::Message(msg)).unwrap();
        }

        // Manual rotation
        manager.rotate().unwrap();

        // Trigger compression manually
        manager.trigger_compression().await.unwrap();

        // A fresh, small rotated segment is compressed; the active one is not.
        let segments = manager.find_session_segments(&session_id).unwrap();
        let names: Vec<String> = segments
            .iter()
            .map(|(_, p)| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert!(
            names.contains(&format!("{session_id}.1.jsonl.gz")),
            "{names:?}"
        );
        assert!(names.iter().all(|n| !n.ends_with(".1.jsonl")), "{names:?}");
        assert!(
            names
                .iter()
                .any(|n| n.ends_with(".jsonl") && !n.contains(".1.")),
            "{names:?}"
        );

        // Load session should work across compressed segments
        let (header, events, warnings) = manager.load_session(&session_id).unwrap();
        assert_eq!(header.id, session_id);
        assert_eq!(
            message_contents(&events),
            ["Test message 0", "Test message 1", "Test message 2"]
        );
        assert!(warnings.is_empty());
    }

    #[tokio::test]
    async fn repeated_rotations_keep_every_segment_in_order() {
        let dir = tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let mut manager =
            SessionManager::with_storage_root(root.join("sessions"), Some(create_test_config()))
                .unwrap();
        let id = manager.start_session(&root, &root).unwrap();
        for i in 0..3 {
            manager
                .log_event(user_message(format!("Message {i}")))
                .unwrap();
            manager.rotate().unwrap();
            if i == 0 {
                manager.trigger_compression().await.unwrap();
            }
        }
        manager.log_event(user_message("Message 3".into())).unwrap();
        manager.flush().unwrap();

        let indices: Vec<u32> = manager
            .find_session_segments(&id)
            .unwrap()
            .iter()
            .map(|(i, _)| *i)
            .collect();
        assert_eq!(indices, [1, 2, 3, 0]);

        let (header, events, warnings) = manager.load_session(&id).unwrap();
        assert_eq!(header.segment_index, 0);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            message_contents(&events),
            ["Message 0", "Message 1", "Message 2", "Message 3"]
        );
    }

    #[tokio::test]
    async fn cleanup_keeps_newest_rotated_segments_without_compression() {
        let dir = tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let mut config = create_test_config();
        config.compress_after_rotation = Some(false);
        config.keep_rotated_segments = Some(2);
        let mut manager =
            SessionManager::with_storage_root(root.join("sessions"), Some(config)).unwrap();
        let id = manager.start_session(&root, &root).unwrap();
        for i in 0..4 {
            manager
                .log_event(user_message(format!("Message {i}")))
                .unwrap();
            manager.rotate().unwrap();
        }

        manager.trigger_compression().await.unwrap();

        let segments = manager.find_session_segments(&id).unwrap();
        let mut rotated: Vec<u32> = segments
            .iter()
            .filter(|(i, _)| *i >= 1)
            .map(|(i, _)| *i)
            .collect();
        rotated.sort_unstable();
        assert_eq!(rotated, [3, 4]);
        assert!(
            segments
                .iter()
                .all(|(_, p)| p.extension().unwrap() == "jsonl")
        );
    }
}
