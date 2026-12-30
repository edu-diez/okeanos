use crate::prelude::*;

pub(crate) struct AcpPrompt {
    id: serde_json::Value,
    text: String,
    images: Vec<okeanos::model::ImagePart>,
}

pub(crate) struct AcpSession {
    prompt_tx: mpsc::Sender<AcpPrompt>,
    cancel: Arc<std::sync::Mutex<Option<mpsc::Sender<()>>>>,
    /// Set (under the `cancel` lock) once the client is gone: no further turn may start.
    closing: Arc<std::sync::atomic::AtomicBool>,
    /// The session's prompt loop; it ends once `prompt_tx` is dropped and the running turn ends.
    task: tokio::task::JoinHandle<()>,
}

impl AcpSession {
    /// Stop serving: cancel the running turn and discard queued prompts.
    fn close(&self) {
        let cancel = self.cancel.lock().unwrap();
        self.closing
            .store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(stop) = cancel.as_ref() {
            let _ = stop.try_send(());
        }
    }
}

pub(crate) type AcpPending = Arc<
    std::sync::Mutex<
        std::collections::HashMap<String, tokio::sync::oneshot::Sender<serde_json::Value>>,
    >,
>;

pub(crate) static ACP_PERM_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[derive(Clone)]
pub(crate) struct AcpCtx {
    session_id: String,
    out_tx: mpsc::UnboundedSender<serde_json::Value>,
    pending: AcpPending,
    approval_tx: mpsc::Sender<Approval>,
    /// `Some` when the CLI approval policy decides without asking the client.
    auto_decision: Option<ApprovalDecision>,
    session: Arc<Mutex<SessionManager>>,
}

impl AcpCtx {
    async fn handle_event(&self, event: Event) {
        self.session.lock().await.log_event(event.clone()).ok();

        if let Event::ApprovalRequest(req) = &event {
            let ctx = self.clone();
            let req = req.clone();
            tokio::spawn(async move {
                let decision = match ctx.auto_decision.clone() {
                    Some(d) => d,
                    None => {
                        let rpc_id = format!(
                            "perm-{}",
                            ACP_PERM_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                        );
                        let (tx, rx) = tokio::sync::oneshot::channel();
                        ctx.pending.lock().unwrap().insert(rpc_id.clone(), tx);
                        let _ = ctx.out_tx.send(okeanos::acp::permission_request(
                            &rpc_id,
                            &ctx.session_id,
                            &req,
                        ));
                        match rx.await {
                            Ok(v) => okeanos::acp::permission_decision(&v),
                            Err(_) => ApprovalDecision::Deny,
                        }
                    }
                };
                let _ = ctx
                    .approval_tx
                    .send(Approval {
                        id: req.id,
                        decision,
                    })
                    .await;
            });
            return;
        }

        if let Some(update) = okeanos::acp::event_to_update(&self.session_id, &event) {
            let _ = self.out_tx.send(update);
        }
    }
}

/// Create one ACP session: a fully wired `ReactLoop` owned by a task that
/// serves prompts sequentially and streams events as `session/update`.
pub(crate) async fn acp_new_session(
    cli: &Cli,
    config: &Config,
    cwd: Option<String>,
    out_tx: mpsc::UnboundedSender<serde_json::Value>,
    pending: AcpPending,
    model_override: Option<Arc<ActiveModel>>,
) -> anyhow::Result<(String, AcpSession)> {
    let (model_name, model_capabilities, generation_params) = apply_cli_overrides(cli, config)?;

    let root = match cwd {
        Some(c) => std::path::PathBuf::from(c),
        None => cli
            .root
            .clone()
            .unwrap_or_else(|| std::path::PathBuf::from(".")),
    };
    let project_root = std::fs::canonicalize(&root).context("failed to resolve session cwd")?;
    let cwd = project_root.clone();
    let perms = config.permissions.as_ref();
    let extra_write_roots = perms
        .and_then(|p| p.extra_write_roots.as_ref())
        .into_iter()
        .flatten()
        .map(|r| std::path::PathBuf::from(shellexpand::tilde(r).as_ref()));
    let execution_scope = okeanos::tool::workspace::WorkspaceScope::new(
        &project_root,
        extra_write_roots,
        okeanos::tool::sandbox::SandboxPolicy {
            mode: perms
                .and_then(|p| p.sandbox.as_deref())
                .and_then(|m| m.parse().ok())
                .unwrap_or_default(),
            network: perms.and_then(|p| p.sandbox_network).unwrap_or(false),
            roots: Vec::new(),
        },
        perms.and_then(|p| p.protect_secrets).unwrap_or(true),
        perms.and_then(|p| p.env_allowlist.clone()),
    )
    .map_err(anyhow::Error::msg)
    .context("failed to configure session workspace")?;

    let project_dir = okeanos::config::trust::project_dir(Some(&project_root));
    let trusted = okeanos::config::trust::is_trusted(Some(&project_dir));
    let (exec_rules, dropped) = okeanos::harness::exec_policy::load_all(&project_dir, trusted)
        .map_err(anyhow::Error::msg)
        .context("invalid exec-policy file")?;
    if dropped > 0 {
        eprintln!(
            "[ACP] ignored {dropped} `allow` rule(s) in the untrusted project's {}",
            okeanos::harness::exec_policy::FILE_NAME
        );
    }

    let mut session_manager =
        SessionManager::new_with_config(&project_root, config.rotation.clone())
            .context("failed to create session manager")?;
    let session_id = session_manager
        .start_session(&cwd, &project_root)
        .context("failed to start session")?;
    let session = Arc::new(Mutex::new(session_manager));

    let (event_tx, event_rx) = okeanos::events::event_channel();
    let model_tier = model_capabilities.tier;
    // Context-sized resources (tool set, memory, budgets); prompt style follows model_tier.
    let resource_tier = model_capabilities.resource_tier();
    let max_context = model_capabilities.max_context;
    let context_cap = config
        .context
        .as_ref()
        .and_then(|c| c.cap)
        .unwrap_or(model_capabilities.max_context)
        .max(1);
    let model = model_override
        .unwrap_or_else(|| build_active_model(config, &model_name, &model_capabilities));

    let memory_cfg = MemoryConfig::from_section(config.memory.as_ref());
    let project_ctx = ProjectContext::load(
        &project_root,
        &cwd,
        user_config_dir().as_deref(),
        resource_tier,
        &memory_cfg,
    );
    let skills_dir = config.model.as_ref().and_then(|m| m.skills_dir.as_deref());
    let system_prompt = build_system_prompt_with_context(model_tier, skills_dir, &project_ctx)
        .context("failed to build system prompt")?;

    let cost_tracker = build_cost_tracker(config, &model_name, &model_capabilities);

    let edit_format = model_capabilities.edit_format;
    let conversation =
        Conversation::with_system_prompt(system_prompt, context_cap, model_capabilities);

    let todo_list = TodoList::new();
    let mut tools = okeanos::tool::builtin_registry_with_workspace(
        model_tier,
        max_context,
        edit_format,
        &todo_list,
        execution_scope.clone(),
    );
    register_memory_tool(&mut tools, &memory_cfg, resource_tier, &project_root);
    register_skill_tool(&mut tools, skills_dir, &project_root);
    #[cfg(feature = "mcp")]
    let _mcp_client = { init_mcp_client(&mut tools, config).await? };

    let agent_registry = Arc::new(
        config
            .load_agent_registry(Arc::new(tools.clone()))
            .context("failed to load agent registry")?,
    );
    let allow_list = config
        .permissions
        .as_ref()
        .and_then(|p| p.allow_list.clone())
        .unwrap_or_else(|| vec!["todo".to_string()]);

    let (approval_tx, approval_rx) = mpsc::channel(16);
    let react_config = ReactConfig {
        max_iterations: config.context.as_ref().and_then(|c| c.max_iterations),
        max_elapsed_sec: config.context.as_ref().and_then(|c| c.max_elapsed_sec),
        generation_params,
        fallback: config.react_fallback_config(),
        ..Default::default()
    };

    let mut loop_ = ReactLoop::new(model, conversation, tools, react_config, event_tx)
        .with_policy(build_policy_with_exec_rules(
            config, cli, allow_list, exec_rules,
        ))
        .with_hooks(build_hooks(config, &project_root))
        .with_approval_receiver(approval_rx)
        .with_project_root(project_root.clone())
        .with_compaction(okeanos::context::CompactionConfig::from_section(
            config.compaction.as_ref(),
        ))
        .with_verify(config.verify.as_ref())
        .with_checks(&config.checks)
        .with_model_overrides(config, &model_name)
        .with_agent_registry(agent_registry);
    loop_ = loop_.with_workspace_scope(execution_scope);
    if let Some(summarizer) = build_summarizer(config) {
        loop_ = loop_.with_summarizer_model(summarizer);
    }
    if config
        .snapshots
        .as_ref()
        .and_then(|s| s.enabled)
        .unwrap_or(false)
        || cli.snapshots
    {
        loop_ = loop_.with_snapshot_store(
            SnapshotStore::new(&project_root).context("failed to create snapshot store")?,
        );
    }
    loop_ = loop_.with_cost_tracker(cost_tracker);

    let ctx = AcpCtx {
        session_id: session_id.clone(),
        out_tx: out_tx.clone(),
        pending,
        approval_tx,
        auto_decision: match cli.approval_policy {
            okeanos::cli::ApprovalPolicy::Auto => Some(ApprovalDecision::Allow),
            okeanos::cli::ApprovalPolicy::Deny => Some(ApprovalDecision::Deny),
            okeanos::cli::ApprovalPolicy::Prompt => None,
        },
        session,
    };

    let (prompt_tx, mut prompt_rx) = mpsc::channel::<AcpPrompt>(8);
    let cancel: Arc<std::sync::Mutex<Option<mpsc::Sender<()>>>> = Arc::default();
    let cancel_task = cancel.clone();
    let closing = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let closing_task = closing.clone();

    let task = tokio::spawn(async move {
        use okeanos::harness::{LoopDecision, ReactError};
        let mut event_rx = event_rx;
        while let Some(job) = prompt_rx.recv().await {
            let (stop_tx, stop_rx) = mpsc::channel(1);
            {
                let mut cancel = cancel_task.lock().unwrap();
                // The client is gone: drop this and every queued prompt unstarted.
                if closing_task.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                *cancel = Some(stop_tx);
            }

            let result = {
                let turn = loop_.run_turn_with_images(job.text, job.images, stop_rx);
                tokio::pin!(turn);
                loop {
                    tokio::select! {
                        biased;
                        ev = event_rx.recv() => {
                            if let Ok(ev) = ev {
                                ctx.handle_event(ev).await;
                            }
                        }
                        r = &mut turn => break r,
                    }
                }
            };
            *cancel_task.lock().unwrap() = None;
            while let Ok(ev) = event_rx.try_recv() {
                ctx.handle_event(ev).await;
            }

            let reply = match result {
                Ok(LoopDecision::Complete(_) | LoopDecision::Continue) => {
                    okeanos::acp::response(&job.id, okeanos::acp::prompt_result("end_turn"))
                }
                Ok(LoopDecision::Stop(_)) | Err(ReactError::MaxIterations { .. }) => {
                    okeanos::acp::response(
                        &job.id,
                        okeanos::acp::prompt_result("max_turn_requests"),
                    )
                }
                Err(ReactError::Interrupted) => {
                    okeanos::acp::response(&job.id, okeanos::acp::prompt_result("cancelled"))
                }
                Err(e) => okeanos::acp::error_response(&job.id, -32000, &e.to_string()),
            };
            let _ = ctx.out_tx.send(reply);
        }
        ctx.session.lock().await.end_session().ok();
    });

    Ok((
        session_id,
        AcpSession {
            prompt_tx,
            cancel,
            closing,
            task,
        },
    ))
}

/// Longest JSON-RPC message accepted from the client; longer ones are skipped.
const MAX_ACP_FRAME_BYTES: usize = 64 * 1024 * 1024;
/// Messages queued behind a stalled stdout before the client is treated as gone.
const MAX_ACP_OUTPUT_BACKLOG: usize = 10_000;

enum AcpFrame {
    Line(String),
    TooLong(usize),
    Eof,
}

/// Read one newline-delimited frame, holding at most `max` bytes of it in memory.
async fn read_acp_frame<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    max: usize,
) -> std::io::Result<AcpFrame> {
    use tokio::io::AsyncBufReadExt;
    let mut buf = Vec::new();
    let mut total = 0usize;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if total == 0 {
                return Ok(AcpFrame::Eof);
            }
            break;
        }
        let (chunk, done) = match available.iter().position(|b| *b == b'\n') {
            Some(i) => (&available[..=i], true),
            None => (available, false),
        };
        let n = chunk.len();
        total += n;
        if total <= max {
            buf.extend_from_slice(chunk);
        } else {
            buf = Vec::new();
        }
        reader.consume(n);
        if done {
            break;
        }
    }
    if total > max {
        return Ok(AcpFrame::TooLong(total));
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
    }
    String::from_utf8(buf)
        .map(AcpFrame::Line)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

/// Agent Client Protocol server over stdio (newline-delimited JSON-RPC).
/// stdout carries protocol messages only; diagnostics go to stderr.
pub(crate) async fn run_acp(cli: &Cli, config: &Config) -> anyhow::Result<()> {
    use okeanos::acp::{self, AcpRequest};
    use tokio::io::AsyncWriteExt;

    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<serde_json::Value>();
    // Resolves once the writer stops (stdout closed or the client stopped reading).
    let (gone_tx, mut gone_rx) = tokio::sync::oneshot::channel::<()>();
    let writer = tokio::spawn(async move {
        let _gone = gone_tx;
        let mut stdout = tokio::io::stdout();
        let mut tick = tokio::time::interval(std::time::Duration::from_millis(100));
        while let Some(msg) = out_rx.recv().await {
            let mut line = msg.to_string();
            line.push('\n');
            let write = async {
                stdout.write_all(line.as_bytes()).await?;
                stdout.flush().await
            };
            tokio::pin!(write);
            let written = loop {
                tokio::select! {
                    r = &mut write => break r.is_ok(),
                    _ = tick.tick() => {
                        if out_rx.len() > MAX_ACP_OUTPUT_BACKLOG {
                            eprintln!(
                                "[ACP] client is not reading output ({} messages queued); disconnecting",
                                out_rx.len()
                            );
                            break false;
                        }
                    }
                }
            };
            if !written {
                break;
            }
        }
    });

    let pending: AcpPending = Arc::default();
    let mut sessions: std::collections::HashMap<String, AcpSession> =
        std::collections::HashMap::new();
    let mut reader = tokio::io::BufReader::new(tokio::io::stdin());

    loop {
        let frame = tokio::select! {
            frame = read_acp_frame(&mut reader, MAX_ACP_FRAME_BYTES) => frame?,
            _ = &mut gone_rx => break,
        };
        let line = match frame {
            AcpFrame::Eof => break,
            AcpFrame::TooLong(n) => {
                eprintln!(
                    "[ACP] ignoring message of {n} bytes (limit {MAX_ACP_FRAME_BYTES} bytes)"
                );
                continue;
            }
            AcpFrame::Line(line) => line,
        };
        if line.trim().is_empty() {
            continue;
        }

        // Replies to requests we sent (permission prompts).
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line)
            && let Some((id, res)) = acp::parse_client_response(&v)
        {
            let waiter = pending.lock().unwrap().remove(&id);
            if let Some(tx) = waiter {
                let _ =
                    tx.send(res.unwrap_or_else(
                        |_| serde_json::json!({"outcome": {"outcome": "cancelled"}}),
                    ));
            }
            continue;
        }

        let request = match acp::parse_request(&line) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("[ACP] ignoring malformed message: {e}");
                continue;
            }
        };
        match request {
            AcpRequest::Initialize { id } => {
                let _ = out_tx.send(acp::response(&id, acp::initialize_result()));
            }
            AcpRequest::NewSession { id, cwd } => {
                match acp_new_session(cli, config, cwd, out_tx.clone(), pending.clone(), None).await
                {
                    Ok((sid, session)) => {
                        let _ =
                            out_tx.send(acp::response(&id, serde_json::json!({"sessionId": sid})));
                        sessions.insert(sid, session);
                    }
                    Err(e) => {
                        let _ = out_tx.send(acp::error_response(&id, -32000, &format!("{e:#}")));
                    }
                }
            }
            AcpRequest::Prompt {
                id,
                session_id,
                text,
                images,
            } => match sessions.get(&session_id) {
                Some(s) => {
                    if s.prompt_tx
                        .try_send(AcpPrompt {
                            id: id.clone(),
                            text,
                            images,
                        })
                        .is_err()
                    {
                        let _ = out_tx.send(acp::error_response(&id, -32000, "session is busy"));
                    }
                }
                None => {
                    let _ = out_tx.send(acp::error_response(&id, -32602, "unknown sessionId"));
                }
            },
            AcpRequest::Cancel { session_id } => {
                if let Some(s) = sessions.get(&session_id)
                    && let Some(stop) = s.cancel.lock().unwrap().clone()
                {
                    let _ = stop.try_send(());
                }
            }
            AcpRequest::Unsupported { id, method } => {
                if let Some(id) = id {
                    let _ = out_tx.send(acp::error_response(
                        &id,
                        -32601,
                        &format!("method not found: {method}"),
                    ));
                }
            }
        }
    }

    // Stdin closed (or the client stopped reading): interrupt running turns, resolve
    // permission prompts the client can no longer answer, and wait for every session together
    // under one deadline so their logs end cleanly. Stragglers are aborted, then output is
    // flushed within a short bound.
    let grace = std::time::Duration::from_secs(10);
    let deadline = tokio::time::Instant::now() + grace;
    let mut tasks = Vec::with_capacity(sessions.len());
    for (_, session) in sessions.drain() {
        session.close();
        tasks.push(session.task);
    }
    pending.lock().unwrap().clear();
    if tokio::time::timeout_at(deadline, futures::future::join_all(tasks.iter_mut()))
        .await
        .is_err()
    {
        let stragglers: Vec<_> = tasks.into_iter().filter(|t| !t.is_finished()).collect();
        eprintln!(
            "[ACP] {} session(s) did not finish after stdin closed; aborting",
            stragglers.len()
        );
        for task in &stragglers {
            task.abort();
        }
        for task in stragglers {
            let _ = task.await;
        }
    }
    drop(out_tx);
    let flush_deadline =
        deadline.max(tokio::time::Instant::now() + std::time::Duration::from_secs(2));
    let writer_abort = writer.abort_handle();
    if tokio::time::timeout_at(flush_deadline, writer)
        .await
        .is_err()
    {
        writer_abort.abort();
        eprintln!("[ACP] output did not flush after stdin closed; exiting");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use okeanos::events::{ToolCall, ToolCallStatus};
    use okeanos::model::mock::MockModel;
    use std::time::Duration;

    /// Point session storage at one temp folder for this test process, so tests that run a
    /// real session never write under the user's data directory.
    fn isolate_session_storage() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let dir = tempfile::tempdir().expect("temp dir for sessions").keep();
            // SAFETY: test-only; set once before any test in this process creates a session.
            unsafe { std::env::set_var("OKEANOS_SESSIONS_DIR", dir) };
        });
    }

    fn call(id: &str, name: &str, args: serde_json::Value) -> ToolCall {
        ToolCall {
            id: id.into(),
            name: name.into(),
            args,
            status: ToolCallStatus::Pending,
        }
    }

    #[tokio::test]
    async fn oversized_acp_frames_are_skipped_without_buffering() {
        let input = format!("{}\n{{\"a\":1}}\r\ntail", "x".repeat(100));
        let mut reader = tokio::io::BufReader::with_capacity(8, input.as_bytes());
        assert!(matches!(
            read_acp_frame(&mut reader, 16).await.unwrap(),
            AcpFrame::TooLong(101)
        ));
        assert!(
            matches!(read_acp_frame(&mut reader, 16).await.unwrap(), AcpFrame::Line(l) if l == "{\"a\":1}")
        );
        assert!(
            matches!(read_acp_frame(&mut reader, 16).await.unwrap(), AcpFrame::Line(l) if l == "tail")
        );
        assert!(matches!(
            read_acp_frame(&mut reader, 16).await.unwrap(),
            AcpFrame::Eof
        ));
    }

    #[tokio::test]
    async fn acp_session_cwd_controls_tools() {
        isolate_session_storage();
        let launch = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        std::fs::write(workspace.path().join("seed.txt"), "from session workspace").unwrap();
        std::fs::write(workspace.path().join("removed.txt"), "remove me").unwrap();
        let mut cli =
            Cli::try_parse_from(["okeanos", "--acp", "--approval-policy", "auto"]).unwrap();
        cli.root = Some(launch.path().to_path_buf());
        let mut config = Config::default();
        config.model = Some(okeanos::config::ModelSection {
            tier: Some("frontier".into()),
            ..Default::default()
        });
        let (model_name, capabilities, _) = apply_cli_overrides(&cli, &config).unwrap();
        let mock = MockModel::new(capabilities, model_name);
        mock.push_response(MockModel::tool_call_response(
            "",
            vec![
                call("read", "read", serde_json::json!({"path":"seed.txt"})),
                call(
                    "write",
                    "write",
                    serde_json::json!({"path":"created.txt","content":"before"}),
                ),
                call(
                    "run",
                    "run",
                    if cfg!(windows) {
                        serde_json::json!({"command":"cmd","args":["/C","cd > process-cwd.txt"]})
                    } else {
                        serde_json::json!({"command":"sh","args":["-c","pwd > process-cwd.txt"]})
                    },
                ),
            ],
        ));
        mock.push_response(MockModel::tool_call_response(
            "",
            vec![
                call(
                    "edit",
                    "edit",
                    serde_json::json!({
                        "path":"created.txt",
                        "old_str":"before",
                        "new_str":"after"
                    }),
                ),
                call(
                    "delete",
                    "delete",
                    serde_json::json!({"path":"removed.txt"}),
                ),
            ],
        ));
        mock.push_response(MockModel::text_response("done"));

        let (out_tx, mut out_rx) = mpsc::unbounded_channel();
        let (session_id, session) = acp_new_session(
            &cli,
            &config,
            Some(workspace.path().to_string_lossy().into_owned()),
            out_tx,
            Arc::default(),
            Some(Arc::new(ActiveModel::Mock(mock))),
        )
        .await
        .unwrap();
        session
            .prompt_tx
            .send(AcpPrompt {
                id: serde_json::json!("prompt-1"),
                text: "read, edit, delete, and run in this workspace".into(),
                images: Vec::new(),
            })
            .await
            .unwrap();

        let mut output = String::new();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let message = out_rx.recv().await.unwrap();
                output.push_str(&message.to_string());
                if message.get("id") == Some(&serde_json::json!("prompt-1")) {
                    break;
                }
            }
        })
        .await
        .expect("ACP prompt should complete");

        assert_eq!(
            std::fs::read_to_string(workspace.path().join("seed.txt")).unwrap(),
            "from session workspace"
        );
        assert_eq!(
            std::fs::read_to_string(workspace.path().join("created.txt")).unwrap(),
            "after"
        );
        assert!(!workspace.path().join("removed.txt").exists());
        assert!(!launch.path().join("created.txt").exists());
        let process_cwd =
            std::fs::read_to_string(workspace.path().join("process-cwd.txt")).unwrap();
        let canonical_workspace = workspace.path().canonicalize().unwrap();
        let canonical_workspace = canonical_workspace.to_string_lossy();
        assert_eq!(
            process_cwd.trim(),
            canonical_workspace.trim_start_matches(r"\\?\")
        );
        assert!(output.contains("from session workspace"));
        assert!(output.contains(&session_id));

        drop(session);
    }

    #[tokio::test]
    async fn acp_closed_session_starts_no_queued_turn() {
        isolate_session_storage();
        let workspace = tempfile::tempdir().unwrap();
        let cli = Cli::try_parse_from(["okeanos", "--acp", "--approval-policy", "auto"]).unwrap();
        let mut config = Config::default();
        config.model = Some(okeanos::config::ModelSection {
            tier: Some("frontier".into()),
            ..Default::default()
        });
        let (model_name, capabilities, _) = apply_cli_overrides(&cli, &config).unwrap();
        let mock = MockModel::new(capabilities, model_name);
        mock.push_response(MockModel::tool_call_response(
            "",
            vec![call(
                "write",
                "write",
                serde_json::json!({"path":"late.txt","content":"ran after disconnect"}),
            )],
        ));
        mock.push_response(MockModel::text_response("done"));
        let (out_tx, _out_rx) = mpsc::unbounded_channel();
        let (_, session) = acp_new_session(
            &cli,
            &config,
            Some(workspace.path().to_string_lossy().into_owned()),
            out_tx,
            Arc::default(),
            Some(Arc::new(ActiveModel::Mock(mock))),
        )
        .await
        .unwrap();

        session.close();
        session
            .prompt_tx
            .send(AcpPrompt {
                id: serde_json::json!("queued"),
                text: "write a file".into(),
                images: Vec::new(),
            })
            .await
            .unwrap();
        let AcpSession {
            prompt_tx, task, ..
        } = session;
        drop(prompt_tx);
        tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .expect("closed session should stop")
            .unwrap();
        assert!(!workspace.path().join("late.txt").exists());
    }

    #[tokio::test]
    async fn acp_sessions_keep_independent_roots() {
        isolate_session_storage();
        let launch = tempfile::tempdir().unwrap();
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let mut cli =
            Cli::try_parse_from(["okeanos", "--acp", "--approval-policy", "auto"]).unwrap();
        cli.root = Some(launch.path().to_path_buf());
        let mut config = Config::default();
        config.model = Some(okeanos::config::ModelSection {
            tier: Some("frontier".into()),
            ..Default::default()
        });
        let (model_name, capabilities, _) = apply_cli_overrides(&cli, &config).unwrap();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel();
        let pending: AcpPending = Arc::default();

        let mut sessions = Vec::new();
        for (root, path) in [(first.path(), "first.txt"), (second.path(), "second.txt")] {
            let mock = MockModel::new(capabilities.clone(), model_name.clone());
            mock.push_response(MockModel::tool_call_response(
                "",
                vec![call(
                    "write",
                    "write",
                    serde_json::json!({"path":path,"content":path}),
                )],
            ));
            mock.push_response(MockModel::text_response("done"));
            let (_, session) = acp_new_session(
                &cli,
                &config,
                Some(root.to_string_lossy().into_owned()),
                out_tx.clone(),
                pending.clone(),
                Some(Arc::new(ActiveModel::Mock(mock))),
            )
            .await
            .unwrap();
            sessions.push(session);
        }

        for (i, session) in sessions.iter().enumerate() {
            session
                .prompt_tx
                .send(AcpPrompt {
                    id: serde_json::json!(format!("prompt-{i}")),
                    text: "write in this session workspace".into(),
                    images: Vec::new(),
                })
                .await
                .unwrap();
        }
        let mut replies = 0;
        tokio::time::timeout(Duration::from_secs(10), async {
            while replies < sessions.len() {
                let message = out_rx.recv().await.unwrap();
                if message
                    .get("id")
                    .is_some_and(|id| id == "prompt-0" || id == "prompt-1")
                {
                    replies += 1;
                }
            }
        })
        .await
        .expect("both ACP sessions should complete");

        assert_eq!(
            std::fs::read_to_string(first.path().join("first.txt")).unwrap(),
            "first.txt"
        );
        assert_eq!(
            std::fs::read_to_string(second.path().join("second.txt")).unwrap(),
            "second.txt"
        );
        assert!(!first.path().join("second.txt").exists());
        assert!(!second.path().join("first.txt").exists());
        assert!(!launch.path().join("first.txt").exists());
        assert!(!launch.path().join("second.txt").exists());
        drop(sessions);
    }

    #[tokio::test]
    async fn acp_denied_write_does_not_change_session_workspace() {
        isolate_session_storage();
        let launch = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let mut cli =
            Cli::try_parse_from(["okeanos", "--acp", "--approval-policy", "deny"]).unwrap();
        cli.root = Some(launch.path().to_path_buf());
        let mut config = Config::default();
        config.model = Some(okeanos::config::ModelSection {
            tier: Some("frontier".into()),
            ..Default::default()
        });
        let (model_name, capabilities, _) = apply_cli_overrides(&cli, &config).unwrap();
        let mock = MockModel::new(capabilities, model_name);
        mock.push_response(MockModel::tool_call_response(
            "",
            vec![call(
                "write",
                "write",
                serde_json::json!({"path":"denied.txt","content":"must not persist"}),
            )],
        ));
        mock.push_response(MockModel::text_response("done"));

        let (out_tx, mut out_rx) = mpsc::unbounded_channel();
        let (_, session) = acp_new_session(
            &cli,
            &config,
            Some(workspace.path().to_string_lossy().into_owned()),
            out_tx,
            Arc::default(),
            Some(Arc::new(ActiveModel::Mock(mock))),
        )
        .await
        .unwrap();
        session
            .prompt_tx
            .send(AcpPrompt {
                id: serde_json::json!("denied-prompt"),
                text: "try writing a file".into(),
                images: Vec::new(),
            })
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(message) = out_rx.recv().await {
                if message.get("id") == Some(&serde_json::json!("denied-prompt")) {
                    break;
                }
            }
        })
        .await
        .expect("denied ACP prompt should complete");

        assert!(!workspace.path().join("denied.txt").exists());
        assert!(!launch.path().join("denied.txt").exists());
        drop(session);
    }

    #[tokio::test]
    async fn acp_background_run_uses_session_scope() {
        isolate_session_storage();
        let launch = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let mut cli =
            Cli::try_parse_from(["okeanos", "--acp", "--approval-policy", "auto"]).unwrap();
        cli.root = Some(launch.path().to_path_buf());
        let mut config = Config::default();
        config.model = Some(okeanos::config::ModelSection {
            tier: Some("frontier".into()),
            ..Default::default()
        });
        let (model_name, capabilities, _) = apply_cli_overrides(&cli, &config).unwrap();
        let mock = MockModel::new(capabilities, model_name);
        mock.push_response(MockModel::tool_call_response(
            "",
            vec![call(
                "run",
                "run",
                if cfg!(windows) {
                    serde_json::json!({
                        "command":"cmd",
                        "args":["/C","cd > background-cwd.txt & echo done"],
                        "background":true
                    })
                } else {
                    serde_json::json!({
                        "command":"sh",
                        "args":["-c","pwd > background-cwd.txt; echo done"],
                        "background":true
                    })
                },
            )],
        ));
        mock.push_response(MockModel::tool_call_response(
            "",
            vec![call(
                "output",
                "job_output",
                serde_json::json!({"id":1,"wait_secs":5}),
            )],
        ));
        mock.push_response(MockModel::text_response("done"));

        let (out_tx, mut out_rx) = mpsc::unbounded_channel();
        let (_, session) = acp_new_session(
            &cli,
            &config,
            Some(workspace.path().to_string_lossy().into_owned()),
            out_tx,
            Arc::default(),
            Some(Arc::new(ActiveModel::Mock(mock))),
        )
        .await
        .unwrap();
        session
            .prompt_tx
            .send(AcpPrompt {
                id: serde_json::json!("background-prompt"),
                text: "run a background process in this workspace".into(),
                images: Vec::new(),
            })
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(message) = out_rx.recv().await {
                if message.get("id") == Some(&serde_json::json!("background-prompt")) {
                    break;
                }
            }
        })
        .await
        .expect("background ACP prompt should complete");

        let process_cwd =
            std::fs::read_to_string(workspace.path().join("background-cwd.txt")).unwrap();
        let canonical_workspace = workspace.path().canonicalize().unwrap();
        let canonical_workspace = canonical_workspace.to_string_lossy();
        assert_eq!(
            process_cwd.trim(),
            canonical_workspace.trim_start_matches(r"\\?\")
        );
        assert!(!launch.path().join("background-cwd.txt").exists());
        drop(session);
    }

    #[tokio::test]
    async fn acp_session_scope_fails_closed() {
        isolate_session_storage();
        let launch = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let bad_root = workspace.path().join("not-a-directory");
        std::fs::write(&bad_root, "file").unwrap();
        let cli = Cli::try_parse_from(["okeanos", "--acp"]).unwrap();
        let (out_tx, _) = mpsc::unbounded_channel();
        let pending: AcpPending = Arc::default();

        let missing = workspace.path().join("missing");
        let error = acp_new_session(
            &cli,
            &Config::default(),
            Some(missing.to_string_lossy().into_owned()),
            out_tx.clone(),
            pending.clone(),
            None,
        )
        .await
        .err()
        .unwrap();
        assert!(format!("{error:#}").contains("failed to resolve session cwd"));

        let error = acp_new_session(
            &cli,
            &Config::default(),
            Some(bad_root.to_string_lossy().into_owned()),
            out_tx.clone(),
            pending.clone(),
            None,
        )
        .await
        .err()
        .unwrap();
        assert!(format!("{error:#}").contains("not a directory"));

        let mut config = Config::default();
        config.permissions = Some(okeanos::config::PermissionsSection {
            extra_write_roots: Some(vec![bad_root.to_string_lossy().into_owned()]),
            ..Default::default()
        });
        let error = acp_new_session(
            &cli,
            &config,
            Some(workspace.path().to_string_lossy().into_owned()),
            out_tx,
            pending,
            None,
        )
        .await
        .err()
        .unwrap();
        assert!(format!("{error:#}").contains("not a directory"));
        assert!(!launch.path().join("created.txt").exists());
    }
}
