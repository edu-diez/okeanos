//! Built-in `run` tool — execute a local process (no shell) with bounded, ordered output.
//!
//! Category: Process (requires approval — local process execution is the permission boundary;
//! `Policy::check_call` scopes session grants and allow-list rules to the command).
//!
//! Behaviour:
//! - Default timeout of 120s (`timeout_secs`, 1..=3600) so a hung command never hangs the agent.
//! - stdout and stderr are merged into one stream in arrival order. Raw bytes are read, so
//!   non-UTF-8 output is decoded lossily instead of stalling the pipe.
//! - Capture memory is bounded: the first and last `CAPTURE_PART` bytes are kept, with the
//!   omitted byte count noted. The result is then truncated to `MAX_OUTPUT_BYTES` with the full
//!   captured text spilled to a temp file.
//! - Completion is detected from process exit, not pipe EOF; a grandchild holding the pipe open
//!   delays the result by at most `DRAIN_GRACE_MS`.
//! - On timeout the whole process tree is killed (Unix: SIGTERM → grace → SIGKILL on the process
//!   group; Windows: Job Object, joined while the child is still suspended) and the output
//!   produced so far is returned with `timed_out: true`. If the future is dropped
//!   (cancellation) the tree is killed as well; a child that cannot be contained is not run.
//! - stdin is closed, there is no TTY (Unix: the child starts a new session without a
//!   controlling terminal) and secret-looking environment variables are not passed to the
//!   child (set `OKEANOS_RUN_INHERIT_ENV=1` to disable scrubbing).
//! - Command lines, list-form commands and string `args` are rewritten into an exact argv by
//!   [`normalize_command`] before approval; shell syntax runs through an explicit shell.

use crate::tool::builtin::{MAX_OUTPUT_BYTES, truncate_output_with_spill};
use crate::tool::tool_trait::{Tool, ToolError, ToolExecutionResult, ToolOutputSink, ToolSpec};
use async_trait::async_trait;
use serde_json::Value;
use std::collections::VecDeque;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::time::{Instant, timeout_at};

#[cfg(unix)]
const GRACE_PERIOD_MS: u64 = 500; // Between SIGTERM and SIGKILL
pub(super) const DRAIN_GRACE_MS: u64 = 250; // Max extra read time after the process exits
const DEFAULT_TIMEOUT_SECS: u64 = 120;
const MAX_TIMEOUT_SECS: u64 = 3600;
pub(super) const CAPTURE_PART: usize = 256 * 1024;
const LIVE_CAP: usize = 256 * 1024; // Max bytes streamed per call

/// Built-in tool for executing local commands.
#[derive(Debug, Default)]
pub struct RunTool {
    cwd: Option<std::path::PathBuf>,
    scope: Option<std::sync::Arc<crate::tool::workspace::WorkspaceScope>>,
}

impl RunTool {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_working_dir(mut self, cwd: std::path::PathBuf) -> Self {
        self.cwd = Some(cwd);
        self
    }

    pub(crate) fn working_dir(&self) -> Option<&std::path::Path> {
        self.cwd.as_deref()
    }

    pub fn with_workspace_scope(
        mut self,
        scope: std::sync::Arc<crate::tool::workspace::WorkspaceScope>,
    ) -> Self {
        self.cwd = Some(scope.base_dir().to_path_buf());
        self.scope = Some(scope);
        self
    }
}
#[async_trait]
impl Tool for RunTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "run",
            if cfg!(windows) {
                "Run one executable with separate args (no shell; stdin closed; no TTY; timeout 120s). Windows listing: {\"command\":\"cmd\",\"args\":[\"/C\",\"dir\"]}; pwd/ls and aliases are not executables."
            } else {
                "Run one executable with separate args (no shell; stdin closed; no TTY; timeout 120s). Example: {\"command\":\"ls\",\"args\":[\"-la\"]}, not {\"command\":\"ls -la\"}."
            },
            serde_json::json!({
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "Executable name or path only, without arguments or surrounding quotes."
                    },
                    "args": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Literal arguments. For shell syntax explicitly run sh with [\"-c\", \"script\"] on Unix, or cmd with [\"/C\", \"script\"] on Windows."
                    },
                    "timeout_secs": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 3600,
                        "description": "Seconds before killing the process tree (default 120; background: unlimited unless set)."
                    },
                    "background": {
                        "type": "boolean",
                        "description": "Start the command as a background job (dev server, watcher) and return its job id immediately. Use job_output to read new output and job_kill to stop it."
                    }
                },
                "required": ["command"]
            }),
        )
        .with_category(crate::tool::tool_trait::ToolCategory::Process)
    }

    async fn execute(&self, args: Value) -> Result<ToolExecutionResult, ToolError> {
        self.execute_streaming(args, ToolOutputSink::discard())
            .await
    }

    async fn execute_streaming(
        &self,
        args: Value,
        sink: ToolOutputSink,
    ) -> Result<ToolExecutionResult, ToolError> {
        let command = args
            .get("command")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidArgs("missing required argument 'command'".into()))?;

        let args_vec: Vec<String> = args
            .get("args")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();

        let timeout_secs = args
            .get("timeout_secs")
            .and_then(|v| v.as_u64())
            .unwrap_or(DEFAULT_TIMEOUT_SECS)
            .clamp(1, MAX_TIMEOUT_SECS);

        if args
            .get("background")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            // Background jobs only time out when the caller asks for it.
            let timeout = args
                .get("timeout_secs")
                .and_then(|v| v.as_u64())
                .map(|s| Duration::from_secs(s.clamp(1, MAX_TIMEOUT_SECS)));
            let id = match &self.scope {
                Some(scope) => {
                    scope
                        .jobs()
                        .start_scoped(command, &args_vec, timeout, scope)
                        .await?
                }
                None => {
                    crate::tool::builtin::jobs::JobManager::global()
                        .start(command, &args_vec, timeout)
                        .await?
                }
            };
            return Ok(ToolExecutionResult::output(format!(
                "Started background job {id} ({command}). Check it with job_output {{\"id\": {id}}}; stop it with job_kill {{\"id\": {id}}}."
            )));
        }

        let (mut child, mut guard, mut rx, readers) = spawn_piped_in_dir(
            command,
            &args_vec,
            self.cwd.as_deref(),
            self.scope.as_deref(),
        )?;

        let mut capture = Capture::default();
        let mut live = LiveOutput::new(sink);
        let deadline = Instant::now() + Duration::from_secs(timeout_secs);
        let mut rx_open = true;

        let status = loop {
            tokio::select! {
                chunk = rx.recv(), if rx_open => match chunk {
                    Some(c) => {
                        live.push(&c);
                        capture.push(&c);
                    }
                    None => rx_open = false,
                },
                status = child.wait() => break Some(status),
                _ = tokio::time::sleep_until(deadline) => break None,
            }
        };

        let (exit_code, timed_out) = match status {
            Some(Ok(status)) => (status.code(), false),
            Some(Err(e)) => {
                return Err(ToolError::ExecutionFailed(format!(
                    "process wait failed: {e}"
                )));
            }
            None => {
                terminate(&mut child, &guard).await;
                (None, true)
            }
        };
        guard.disarm();

        // Collect what is left in the pipes, bounded in time so a grandchild
        // that inherited the pipe cannot stall the result.
        if rx_open {
            let drain_deadline = Instant::now() + Duration::from_millis(DRAIN_GRACE_MS);
            while let Ok(Some(c)) = timeout_at(drain_deadline, rx.recv()).await {
                live.push(&c);
                capture.push(&c);
            }
        }
        live.finish();
        for r in &readers {
            r.abort();
        }

        let mut output = capture.finish();
        if timed_out {
            output.push_str(&format!(
                "\n[timed out after {timeout_secs}s; process tree killed]"
            ));
        } else if let Some(code) = exit_code.filter(|code| *code != 0) {
            output.push_str(&format!("\n[exit code {code}]"));
        } else if output.trim().is_empty() {
            output = format!(
                "[no output; exit code {}]",
                exit_code.map_or_else(|| "unknown".into(), |c| c.to_string())
            );
        }
        let (output, truncated) = truncate_output_with_spill(&output, MAX_OUTPUT_BYTES);

        Ok(ToolExecutionResult {
            output,
            exit_code,
            timed_out,
            cancelled: false,
            truncated,
            images: Vec::new(),
        })
    }

    fn normalize_args(&self, args: &mut Value) {
        normalize_command(args, self.cwd.as_deref());
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn with_workspace_scope(
        &self,
        scope: std::sync::Arc<crate::tool::workspace::WorkspaceScope>,
    ) -> Option<std::sync::Arc<dyn Tool>> {
        Some(std::sync::Arc::new(Self {
            cwd: Some(scope.base_dir().to_path_buf()),
            scope: Some(scope),
        }))
    }
}

/// Shell builtins: not executables, so a command line starting with one needs a shell.
const SHELL_BUILTINS: &[&str] = &[
    "cd", "export", "source", ".", "alias", "unset", "set", "ulimit", "umask", "eval", "type",
    "exit", "shopt", "pushd", "popd", "history", "declare", "local", "let",
];
/// Characters whose meaning needs a shell (expansion, redirection, comments, subshells).
const NEEDS_SHELL: &[char] = &[
    '$', '*', '?', '~', '{', '[', '`', '!', '>', '<', '#', '(', ')', '\n',
];

/// Rewrite the command shapes models send into `command` + `args`, exactly as a shell would
/// interpret them, before validation and approval (so the approved argv is what runs):
///
/// - `command` as a list (`["ls", "-la"]`): first item is the program, the rest are args.
/// - `args` as one string (`"-la"`): appended to the command line.
/// - a command line in `command` (`"ls -la"`, `"git commit -m \"msg\""`): split with POSIX
///   quoting into program and args.
/// - shell syntax (pipes, `&&`, redirects, globs, variables, builtins like `cd`): run through
///   an explicit shell, `sh -c` on Unix or `cmd /C` on Windows. Permission rules see inside
///   `sh -c` scripts.
///
/// A command that names an existing file (a path with spaces) is never split, and Windows
/// paths with backslashes are left alone.
pub fn normalize_command(args: &mut Value, cwd: Option<&std::path::Path>) {
    let Some(obj) = args.as_object_mut() else {
        return;
    };
    if let Some(Value::Array(parts)) = obj.get("command") {
        let words: Vec<Value> = parts.iter().filter(|v| v.is_string()).cloned().collect();
        if words.is_empty() || words.len() != parts.len() {
            return;
        }
        let mut rest = words[1..].to_vec();
        match obj.get("args") {
            Some(Value::Array(extra)) => rest.extend(extra.iter().cloned()),
            Some(Value::String(extra)) => rest.push(Value::String(extra.clone())),
            _ => {}
        }
        obj.insert("command".into(), words[0].clone());
        set_args(obj, rest);
        return;
    }
    let Some(command) = obj.get("command").and_then(Value::as_str) else {
        return;
    };
    let mut line = command.trim().to_string();
    let extra: Vec<Value> = match obj.get("args") {
        Some(Value::String(s)) => {
            if !s.trim().is_empty() {
                line = format!("{line} {}", s.trim());
            }
            Vec::new()
        }
        Some(Value::Array(a)) => a.clone(),
        None | Some(Value::Null) => Vec::new(),
        Some(_) => return,
    };
    if line.is_empty() {
        return;
    }
    let plain_word = !line.contains(char::is_whitespace)
        && !line.contains(NEEDS_SHELL)
        && !line.contains(['"', '\'', '|', '&', ';']);
    let names_file = || {
        let path = std::path::Path::new(&line);
        path.is_file() || cwd.is_some_and(|dir| dir.join(path).is_file())
    };
    if plain_word || names_file() || (cfg!(windows) && line.contains('\\')) {
        obj.insert("command".into(), Value::String(line));
        set_args(obj, extra);
        return;
    }
    let simple = crate::harness::rules::split_script(&line)
        .filter(|segments| segments.len() == 1 && !line.contains(NEEDS_SHELL))
        .and_then(|mut segments| segments.pop())
        .filter(|words| !SHELL_BUILTINS.contains(&words[0].as_str()));
    match simple {
        Some(words) => {
            let mut rest: Vec<Value> = words[1..].iter().cloned().map(Value::String).collect();
            rest.extend(extra);
            obj.insert("command".into(), Value::String(words[0].clone()));
            set_args(obj, rest);
        }
        None if extra.is_empty() => {
            let (shell, flag) = if cfg!(windows) {
                ("cmd", "/C")
            } else {
                ("sh", "-c")
            };
            obj.insert("command".into(), Value::String(shell.into()));
            set_args(obj, vec![flag.into(), Value::String(line)]);
        }
        // Shell syntax plus separate args: ambiguous, leave it to the spawn-error guidance.
        None => {}
    }
}

fn set_args(obj: &mut serde_json::Map<String, Value>, args: Vec<Value>) {
    if args.is_empty() {
        obj.remove("args");
    } else {
        obj.insert("args".into(), Value::Array(args));
    }
}
/// Child, tree guard (kills the tree when dropped while armed), chunk receiver and reader tasks.
pub(super) type Spawned = (
    Child,
    TreeGuard,
    mpsc::Receiver<Vec<u8>>,
    [tokio::task::JoinHandle<()>; 2],
);

/// Spawn `command` with piped, merged-order output.
pub(super) fn spawn_piped_in_dir(
    command: &str,
    args: &[String],
    cwd: Option<&std::path::Path>,
    scope: Option<&crate::tool::workspace::WorkspaceScope>,
) -> Result<Spawned, ToolError> {
    if let Some(scope) = scope {
        scope.guard_run(command, args)?;
    } else {
        crate::tool::workspace::guard_run(command, args)?;
    }
    let wrapped = match scope {
        Some(scope) => crate::tool::sandbox::apply_with(
            crate::tool::sandbox::platform_sandbox().as_ref(),
            scope.sandbox(),
            command,
            args,
        )?,
        None => crate::tool::sandbox::apply(command, args)?,
    };
    let mut cmd = Command::new(&wrapped.program);
    cmd.args(&wrapped.args);
    if let Some(cwd) = cwd {
        cmd.current_dir(cwd);
    }
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    scrub_env(&mut cmd, scope.map(|scope| scope.env_allowlist()));

    // Backstop in case the guard below cannot run.
    cmd.kill_on_drop(true);
    // Start suspended so the child joins its Job Object before it can start anything.
    #[cfg(windows)]
    cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_SUSPENDED);

    #[cfg(unix)]
    {
        // New session: its own process group (so the whole tree can be signalled) and no
        // controlling terminal, so interactive programs fail fast instead of opening the
        // TUI's /dev/tty or stopping on SIGTTIN until the timeout.
        // SAFETY: setsid is async-signal-safe and touches no parent state.
        unsafe {
            cmd.pre_exec(|| {
                nix::unistd::setsid()
                    .map(drop)
                    .map_err(std::io::Error::from)
            });
        }
    }

    let mut child = cmd.spawn().map_err(|e| {
        let mut message = format!("failed to spawn '{command}': {e}");
        if e.kind() == std::io::ErrorKind::NotFound {
            message.push_str(
                ". run treats 'command' as one executable name, not a command line. \
                 Put arguments in 'args'. ",
            );
            if cfg!(windows) {
                message.push_str(
                    "This host is Windows: pwd/ls and PowerShell aliases are not standalone \
                     executables. List files with {\"command\":\"cmd\",\"args\":[\"/C\",\"dir\"]}. \
                     Shell operators (&&, |, >) require an explicit shell invocation: ",
                );
                message.push_str(r#"{"command":"cmd","args":["/C","echo hello && echo world"]}"#);
            } else {
                message.push_str(
                    "Example: {\"command\":\"ls\",\"args\":[\"-la\"]}. \
                     Shell operators (&&, |, >) require an explicit shell invocation: ",
                );
                message.push_str(r#"{"command":"sh","args":["-c","echo hello && echo world"]}"#);
            }
            message.push_str(
                ". Retry with corrected arguments through run; do not retry the same command line \
                 as an executable. If already using an executable name/path, check that it is \
                 installed, on PATH, and the working directory exists.",
            );
        }
        ToolError::ExecutionFailed(message)
    })?;

    // Kills the whole tree if the owning future is dropped (cancellation).
    let guard = TreeGuard::new(&mut child).map_err(|e| {
        ToolError::ExecutionFailed(format!(
            "failed to contain '{command}' for cancellation: {e}"
        ))
    })?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ToolError::ExecutionFailed("failed to capture stdout".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| ToolError::ExecutionFailed("failed to capture stderr".into()))?;

    // Both streams feed one channel so output keeps its arrival order.
    let (tx, rx) = mpsc::channel::<Vec<u8>>(64);
    let readers = [
        tokio::spawn(pump(stdout, tx.clone())),
        tokio::spawn(pump(stderr, tx)),
    ];
    Ok((child, guard, rx, readers))
}

/// Forward raw chunks from a stream until EOF or the receiver goes away.
async fn pump(mut stream: impl AsyncRead + Unpin + Send + 'static, tx: mpsc::Sender<Vec<u8>>) {
    let mut buf = [0u8; 8192];
    loop {
        match stream.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if tx.send(buf[..n].to_vec()).await.is_err() {
                    break;
                }
            }
        }
    }
}

/// Streams captured bytes to the output sink as UTF-8 text, up to `LIVE_CAP` bytes.
struct LiveOutput {
    sink: ToolOutputSink,
    pending: Vec<u8>,
    sent: usize,
    capped: bool,
}

impl LiveOutput {
    fn new(sink: ToolOutputSink) -> Self {
        Self {
            sink,
            pending: Vec::new(),
            sent: 0,
            capped: false,
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        if self.capped || !self.sink.is_active() {
            return;
        }
        let text = decode_utf8(&mut self.pending, chunk, false);
        self.emit(text);
    }

    fn finish(&mut self) {
        if self.capped || !self.sink.is_active() {
            return;
        }
        let text = decode_utf8(&mut self.pending, &[], true);
        self.emit(text);
    }

    fn emit(&mut self, text: String) {
        if text.is_empty() {
            return;
        }
        self.sent += text.len();
        self.sink.send(text);
        if self.sent >= LIVE_CAP {
            self.capped = true;
            self.sink
                .send("\n[live output truncated; the final result has the full head/tail]\n");
        }
    }
}

/// Decode `chunk` appended to `pending`, keeping an incomplete trailing sequence for the next
/// call (or replacing it when `flush` is set). Invalid bytes become U+FFFD.
fn decode_utf8(pending: &mut Vec<u8>, chunk: &[u8], flush: bool) -> String {
    pending.extend_from_slice(chunk);
    let mut out = String::new();
    let mut start = 0;
    loop {
        match std::str::from_utf8(&pending[start..]) {
            Ok(s) => {
                out.push_str(s);
                start = pending.len();
                break;
            }
            Err(e) => {
                let valid = e.valid_up_to();
                out.push_str(&String::from_utf8_lossy(&pending[start..start + valid]));
                start += valid;
                match e.error_len() {
                    Some(n) => {
                        out.push('\u{FFFD}');
                        start += n;
                    }
                    None => {
                        if flush {
                            out.push('\u{FFFD}');
                            start = pending.len();
                        }
                        break;
                    }
                }
            }
        }
    }
    pending.drain(..start);
    out
}

/// Bounded output capture: keeps the head and the most recent tail.
#[derive(Default)]
struct Capture {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    omitted: usize,
}

impl Capture {
    fn push(&mut self, mut chunk: &[u8]) {
        if self.head.len() < CAPTURE_PART {
            let take = (CAPTURE_PART - self.head.len()).min(chunk.len());
            self.head.extend_from_slice(&chunk[..take]);
            chunk = &chunk[take..];
        }
        self.tail.extend(chunk);
        if self.tail.len() > CAPTURE_PART {
            let excess = self.tail.len() - CAPTURE_PART;
            self.tail.drain(..excess);
            self.omitted += excess;
        }
    }

    fn finish(self) -> String {
        let mut bytes = self.head;
        if self.omitted > 0 {
            bytes.extend_from_slice(
                format!("\n...[{} bytes omitted]...\n", self.omitted).as_bytes(),
            );
        }
        bytes.extend(self.tail);
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

/// Owns the child's process tree (Unix process group / Windows Job Object).
/// Dropping it while armed — e.g. on cancellation — kills the whole tree.
pub(super) struct TreeGuard {
    armed: bool,
    #[cfg(unix)]
    pgid: Option<u32>,
    #[cfg(windows)]
    job: Option<job::Job>,
}

impl TreeGuard {
    /// Take ownership of `child`'s tree. On Windows the child must have been created
    /// suspended: it joins the Job Object before it runs, and is killed (and an error
    /// returned) if it cannot join, so no descendant can escape containment.
    fn new(child: &mut Child) -> std::io::Result<Self> {
        #[cfg(windows)]
        let job = {
            let contained = child.raw_handle().and_then(job::Job::containing);
            let started = match (&contained, child.id()) {
                (Some(_), Some(pid)) => job::resume(pid),
                _ => Err(std::io::Error::other(
                    "could not assign the process to a Job Object",
                )),
            };
            if let Err(e) = started {
                let _ = child.start_kill();
                return Err(e);
            }
            contained
        };
        Ok(Self {
            armed: true,
            #[cfg(unix)]
            pgid: child.id(),
            #[cfg(windows)]
            job,
        })
    }

    pub(super) fn kill(&self) {
        #[cfg(unix)]
        if let Some(pgid) = self.pgid {
            use nix::sys::signal::{Signal, killpg};
            use nix::unistd::Pid;
            let _ = killpg(Pid::from_raw(pgid as i32), Signal::SIGKILL);
        }
        #[cfg(windows)]
        if let Some(job) = &self.job {
            job.terminate();
        }
    }

    /// Normal completion: leave any background processes the command started running.
    pub(super) fn disarm(&mut self) {
        self.armed = false;
        #[cfg(windows)]
        if let Some(job) = &self.job {
            job.release();
        }
    }
}

impl Drop for TreeGuard {
    fn drop(&mut self) {
        if self.armed {
            self.kill();
        }
    }
}

#[cfg(windows)]
mod job {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };

    /// A Job Object with kill-on-close semantics holding the child tree.
    pub struct Job(HANDLE);

    // The handle is only used through thread-safe Win32 calls.
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    impl Job {
        /// Create a job and assign `process` to it. Descendants spawned afterwards inherit it.
        pub fn containing(process: *mut c_void) -> Option<Job> {
            // SAFETY: plain Win32 calls on handles we own; `info` is a valid zeroed struct.
            unsafe {
                let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if handle.is_null() {
                    return None;
                }
                let job = Job(handle);
                if !job.set_kill_on_close(true) || AssignProcessToJobObject(handle, process) == 0 {
                    return None;
                }
                Some(job)
            }
        }

        fn set_kill_on_close(&self, on: bool) -> bool {
            // SAFETY: see `containing`.
            unsafe {
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                if on {
                    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                }
                SetInformationJobObject(
                    self.0,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                ) != 0
            }
        }

        pub fn terminate(&self) {
            // SAFETY: valid job handle.
            unsafe {
                TerminateJobObject(self.0, 1);
            }
        }

        /// Stop killing the tree when the handle is closed.
        pub fn release(&self) {
            self.set_kill_on_close(false);
        }
    }

    /// Resume the threads of a process created suspended (a new process has one).
    pub fn resume(pid: u32) -> std::io::Result<()> {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        };
        use windows_sys::Win32::System::Threading::{
            OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
        };
        // SAFETY: plain Win32 calls; every handle opened here is closed here and
        // `entry` is a valid struct with its size set.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return Err(std::io::Error::last_os_error());
            }
            let mut entry: THREADENTRY32 = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
            let mut resumed = false;
            let mut more = Thread32First(snapshot, &mut entry) != 0;
            while more {
                if entry.th32OwnerProcessID == pid {
                    let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                    if !thread.is_null() {
                        resumed |= ResumeThread(thread) != u32::MAX;
                        CloseHandle(thread);
                    }
                }
                more = Thread32Next(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
            if resumed {
                Ok(())
            } else {
                Err(std::io::Error::other("could not resume the process"))
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: closing the handle we own exactly once.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

/// Stop the process tree after a timeout and reap the leader.
pub(super) async fn terminate(child: &mut Child, guard: &TreeGuard) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        use nix::sys::signal::{Signal, killpg};
        use nix::unistd::Pid;
        let _ = killpg(Pid::from_raw(pid as i32), Signal::SIGTERM);
        tokio::time::sleep(Duration::from_millis(GRACE_PERIOD_MS)).await;
    }
    // The leader is not reaped yet, so its pid/pgid cannot have been reused.
    guard.kill();
    let _ = child.kill().await;
}

/// Run a prepared command to completion with the same bounded head/tail capture
/// (stdout and stderr merged), scrubbed environment and process-tree handling as
/// `run`: on timeout the whole tree is stopped. Returns `None` as the status when
/// it timed out.
pub(crate) async fn run_bounded(
    mut cmd: Command,
    limit: Duration,
) -> std::io::Result<(Option<std::process::ExitStatus>, String)> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    scrub_env(&mut cmd, None);
    #[cfg(windows)]
    cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_SUSPENDED);
    #[cfg(unix)]
    {
        // New session, so the whole tree can be signalled on timeout.
        // SAFETY: setsid is async-signal-safe and touches no parent state.
        unsafe {
            cmd.pre_exec(|| {
                nix::unistd::setsid()
                    .map(drop)
                    .map_err(std::io::Error::from)
            });
        }
    }
    let mut child = cmd.spawn()?;
    let mut guard = TreeGuard::new(&mut child)?;
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(64);
    let readers = [
        child
            .stdout
            .take()
            .map(|s| tokio::spawn(pump(s, tx.clone()))),
        child.stderr.take().map(|s| tokio::spawn(pump(s, tx))),
    ];

    let mut capture = Capture::default();
    let deadline = Instant::now() + limit;
    let mut rx_open = true;
    let status = loop {
        tokio::select! {
            chunk = rx.recv(), if rx_open => match chunk {
                Some(c) => capture.push(&c),
                None => rx_open = false,
            },
            status = child.wait() => break Some(status?),
            _ = tokio::time::sleep_until(deadline) => break None,
        }
    };
    if status.is_none() {
        terminate(&mut child, &guard).await;
    }
    guard.disarm();
    if rx_open {
        let drain_deadline = Instant::now() + Duration::from_millis(DRAIN_GRACE_MS);
        while let Ok(Some(c)) = timeout_at(drain_deadline, rx.recv()).await {
            capture.push(&c);
        }
    }
    for r in readers.iter().flatten() {
        r.abort();
    }
    Ok((status, capture.finish()))
}

/// Restrict the child's environment: to the allowlist when one is configured,
/// otherwise by removing credentials.
fn scrub_env(cmd: &mut Command, scope_allowlist: Option<Option<&[String]>>) {
    let allowlist = match scope_allowlist {
        Some(list) => list.map(<[String]>::to_vec),
        None => crate::tool::run_env::allowlist(),
    };
    if let Some(list) = allowlist {
        for (name, _) in std::env::vars_os() {
            let allowed = name
                .to_str()
                .is_some_and(|n| crate::tool::run_env::is_allowed(n, &list));
            if !allowed {
                cmd.env_remove(&name);
            }
        }
        return;
    }
    if std::env::var("OKEANOS_RUN_INHERIT_ENV").is_ok_and(|v| v == "1") {
        return;
    }
    for (name, _) in std::env::vars_os() {
        if let Some(n) = name.to_str()
            && is_secret_var(n)
        {
            cmd.env_remove(n);
        }
    }
}

fn is_secret_var(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    const PREFIXES: &[&str] = &[
        "OKEANOS_",
        "ANTHROPIC_",
        "OPENAI_",
        "GEMINI_",
        "AZURE_OPENAI_",
    ];
    const EXACT: &[&str] = &[
        "GITHUB_TOKEN",
        "GH_TOKEN",
        "AWS_ACCESS_KEY_ID",
        "AWS_SESSION_TOKEN",
        "GOOGLE_API_KEY",
    ];
    const SUFFIXES: &[&str] = &[
        "_API_KEY",
        "_APIKEY",
        "_TOKEN",
        "_SECRET",
        "_PASSWORD",
        "_PRIVATE_KEY",
        "_ACCESS_KEY",
    ];
    const CONTAINS: &[&str] = &["PASSWORD", "SECRET", "CREDENTIAL"];
    PREFIXES.iter().any(|p| n.starts_with(p))
        || EXACT.contains(&n.as_str())
        || SUFFIXES.iter().any(|s| n.ends_with(s))
        || CONTAINS.iter().any(|c| n.contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Run a shell script portably: `sh -c` on Unix, `cmd /C` on Windows.
    fn shell(script: &str) -> Value {
        if cfg!(windows) {
            json!({ "command": "cmd", "args": ["/C", script] })
        } else {
            json!({ "command": "sh", "args": ["-c", script] })
        }
    }

    #[tokio::test]
    async fn test_run_tool_basic() {
        let tool = RunTool::new();
        let result = tool.execute(shell("echo hello world")).await.unwrap();

        assert!(!result.timed_out);
        assert!(!result.cancelled);
        assert_eq!(result.exit_code, Some(0));
        assert!(result.output.contains("hello world"));
    }

    #[tokio::test]
    async fn test_run_tool_timeout_keeps_output_and_kills_tree() {
        let tool = RunTool::new();
        let script = if cfg!(windows) {
            "echo before & ping -n 100 127.0.0.1"
        } else {
            "echo before; sleep 100"
        };
        let mut args = shell(script);
        args["timeout_secs"] = json!(3);
        let start = std::time::Instant::now();
        let result = tool.execute(args).await.unwrap();

        assert!(result.timed_out);
        assert!(result.exit_code.is_none());
        assert!(result.output.contains("before"), "got: {}", result.output);
        assert!(start.elapsed() < Duration::from_secs(15));
    }

    #[tokio::test]
    async fn test_run_tool_missing_command() {
        let tool = RunTool::new();
        let result = tool.execute(json!({})).await;
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("missing required argument 'command'")
        );
    }

    #[tokio::test]
    async fn test_run_tool_nonexistent_command() {
        let tool = RunTool::new();
        let result = tool
            .execute(json!({
                "command": "okeanos-nonexistent-command-12345"
            }))
            .await;

        let error = result.unwrap_err().to_string();
        assert!(error.contains("okeanos-nonexistent-command-12345"));
        assert!(error.contains("installed, on PATH"));
    }

    #[tokio::test]
    async fn test_run_tool_command_line_errors_explain_explicit_arguments() {
        let tool = RunTool::new();
        let example = if cfg!(windows) {
            r#"{"command":"cmd","args":["/C","echo hello && echo world"]}"#
        } else {
            r#"{"command":"sh","args":["-c","echo hello && echo world"]}"#
        };
        for background in [false, true] {
            for command in [
                "ls -la",
                "python3 --version",
                "python3 --version && which python3",
                "echo hello",
            ] {
                let error = tool
                    .execute(json!({"command": command, "background": background}))
                    .await
                    .unwrap_err()
                    .to_string();
                assert!(error.contains(command), "{error}");
                assert!(
                    error.contains(if cfg!(windows) {
                        r#"{"command":"cmd","args":["/C","dir"]}"#
                    } else {
                        r#"{"command":"ls","args":["-la"]}"#
                    }),
                    "{error}"
                );
                if cfg!(windows) {
                    assert!(!error.contains(r#""command":"ls""#), "{error}");
                    assert!(error.contains("This host is Windows"), "{error}");
                }
                assert!(error.contains(example), "{error}");
            }
        }
        let result = tool
            .execute(serde_json::from_str(example).unwrap())
            .await
            .unwrap();
        assert_eq!(result.exit_code, Some(0));
        assert!(result.output.contains("hello") && result.output.contains("world"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_run_tool_explicit_arguments_are_not_shell_expanded() {
        let result = RunTool::new()
            .execute(json!({
                "command": "printf",
                "args": ["%s", "hello world && echo $HOME | cat > file"]
            }))
            .await
            .unwrap();
        assert_eq!(result.exit_code, Some(0));
        assert_eq!(result.output, "hello world && echo $HOME | cat > file");
    }

    #[tokio::test]
    async fn test_run_tool_executable_path_with_spaces() {
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join(if cfg!(windows) {
            "test runner.exe"
        } else {
            "test runner"
        });
        std::fs::copy(std::env::current_exe().unwrap(), &executable).unwrap();
        let result = RunTool::new()
            .execute(json!({"command": executable, "args": ["--help"]}))
            .await
            .unwrap();
        assert_eq!(result.exit_code, Some(0));
        assert!(result.output.contains("--help"));
    }

    #[tokio::test]
    async fn test_run_tool_non_zero_exit() {
        let tool = RunTool::new();
        let result = tool.execute(shell("exit 42")).await.unwrap();

        assert_eq!(result.exit_code, Some(42));
        assert!(
            result.output.ends_with("[exit code 42]"),
            "{}",
            result.output
        );
        assert!(!result.timed_out);
    }

    #[tokio::test]
    async fn test_run_tool_stdin_is_closed() {
        let tool = RunTool::new();
        let script = if cfg!(windows) { "more" } else { "cat" };
        let result = tool.execute(shell(script)).await.unwrap();
        assert!(!result.timed_out);
        assert_eq!(result.output, "[no output; exit code 0]");
    }

    #[test]
    fn every_common_command_shape_becomes_an_exact_argv() {
        let (sh, flag) = if cfg!(windows) {
            ("cmd", "/C")
        } else {
            ("sh", "-c")
        };
        let cases = [
            (
                json!({"command": "ls -la"}),
                json!({"command": "ls", "args": ["-la"]}),
            ),
            (
                json!({"command": " ls  -la ", "args": ["src"]}),
                json!({"command": "ls", "args": ["-la", "src"]}),
            ),
            (
                json!({"command": "ls", "args": "-la src"}),
                json!({"command": "ls", "args": ["-la", "src"]}),
            ),
            (
                json!({"command": ["ls", "-la"]}),
                json!({"command": "ls", "args": ["-la"]}),
            ),
            (
                json!({"command": ["bash", "-lc", "ls -la | head"]}),
                json!({"command": "bash", "args": ["-lc", "ls -la | head"]}),
            ),
            (
                json!({"command": "git commit -m \"fix it\""}),
                json!({"command": "git", "args": ["commit", "-m", "fix it"]}),
            ),
            (
                json!({"command": "sh -c 'ls -la'"}),
                json!({"command": "sh", "args": ["-c", "ls -la"]}),
            ),
            (
                json!({"command": "ls -la | head"}),
                json!({"command": sh, "args": [flag, "ls -la | head"]}),
            ),
            (
                json!({"command": "cd src && ls"}),
                json!({"command": sh, "args": [flag, "cd src && ls"]}),
            ),
            (
                json!({"command": "echo $HOME > out.txt"}),
                json!({"command": sh, "args": [flag, "echo $HOME > out.txt"]}),
            ),
            (
                json!({"command": "cd src"}),
                json!({"command": sh, "args": [flag, "cd src"]}),
            ),
            (json!({"command": "ls"}), json!({"command": "ls"})),
            (
                json!({"command": "ls", "args": []}),
                json!({"command": "ls"}),
            ),
        ];
        for (mut input, want) in cases {
            let original = input.clone();
            normalize_command(&mut input, None);
            assert_eq!(input, want, "{original}");
            normalize_command(&mut input, None);
            assert_eq!(input, want, "not idempotent: {original}");
        }
    }

    #[test]
    fn existing_paths_with_spaces_are_not_split() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("my tool"), "").unwrap();
        let mut args = json!({"command": "my tool"});
        normalize_command(&mut args, Some(dir.path()));
        assert_eq!(args, json!({"command": "my tool"}));
        if cfg!(windows) {
            let mut args = json!({"command": r"C:\Program Files\Git\bin\git.exe --version"});
            normalize_command(&mut args, None);
            assert_eq!(
                args["command"],
                r"C:\Program Files\Git\bin\git.exe --version"
            );
        }
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn test_run_tool_has_no_controlling_terminal() {
        let result = RunTool::new()
            .execute(shell(
                "if (true < /dev/tty) 2>/dev/null; then echo tty; else echo no-tty; fi",
            ))
            .await
            .unwrap();
        assert!(result.output.contains("no-tty"), "{}", result.output);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_run_tool_stderr_captured() {
        let tool = RunTool::new();
        let result = tool.execute(shell("echo error >&2")).await.unwrap();

        assert_eq!(result.exit_code, Some(0));
        assert!(result.output.contains("error"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_run_tool_invalid_utf8_does_not_stall() {
        let tool = RunTool::new();
        let result = tool
            .execute(shell(
                "printf '\\377\\376 start\\n'; yes x | head -c 200000",
            ))
            .await
            .unwrap();
        assert_eq!(result.exit_code, Some(0));
        assert!(result.output.contains("start"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_run_tool_background_grandchild_does_not_hang() {
        let tool = RunTool::new();
        let start = std::time::Instant::now();
        let result = tool.execute(shell("sleep 30 & echo done")).await.unwrap();
        assert_eq!(result.exit_code, Some(0));
        assert!(result.output.contains("done"));
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn test_decode_utf8_handles_split_sequences() {
        let bytes = "héllo €".as_bytes();
        let mut pending = Vec::new();
        let mut out = String::new();
        for b in bytes {
            out.push_str(&decode_utf8(&mut pending, &[*b], false));
        }
        out.push_str(&decode_utf8(&mut pending, &[], true));
        assert_eq!(out, "héllo €");

        let mut pending = Vec::new();
        let mut out = decode_utf8(&mut pending, &[b'a', 0xFF, b'b', 0xE2, 0x82], false);
        out.push_str(&decode_utf8(&mut pending, &[], true));
        assert_eq!(out, "a\u{FFFD}b\u{FFFD}");
    }

    #[tokio::test]
    async fn test_run_tool_streams_output_and_keeps_final_result() {
        let tool = RunTool::new();
        let (sink, mut rx) = ToolOutputSink::channel();
        let result = tool
            .execute_streaming(shell("echo first && echo second"), sink)
            .await
            .unwrap();
        let mut streamed = String::new();
        while let Ok(chunk) = rx.try_recv() {
            streamed.push_str(&chunk);
        }
        assert!(streamed.contains("first") && streamed.contains("second"));
        assert!(streamed.find("first") < streamed.find("second"));
        assert_eq!(result.exit_code, Some(0));
        assert!(result.output.contains("first") && result.output.contains("second"));
    }

    #[test]
    fn test_capture_bounds_memory_and_notes_omission() {
        let mut c = Capture::default();
        let chunk = vec![b'a'; 100_000];
        for _ in 0..20 {
            c.push(&chunk);
        }
        c.push(b"END");
        assert!(c.head.len() <= CAPTURE_PART && c.tail.len() <= CAPTURE_PART);
        let text = c.finish();
        assert!(text.contains("bytes omitted"));
        assert!(text.ends_with("END"));
        assert!(text.len() < 2 * CAPTURE_PART + 100);
    }

    #[test]
    fn test_is_secret_var() {
        for v in [
            "OPENAI_API_KEY",
            "github_token",
            "DB_PASSWORD",
            "OKEANOS_X",
            "AWS_SECRET_ACCESS_KEY",
        ] {
            assert!(is_secret_var(v), "{v}");
        }
        for v in ["PATH", "HOME", "CARGO_HOME", "TERM", "SystemRoot"] {
            assert!(!is_secret_var(v), "{v}");
        }
    }
}
