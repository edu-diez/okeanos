use crate::prelude::*;

/// Run in JSON-RPC mode over stdio.
#[cfg(feature = "rpc")]
pub(crate) async fn run_rpc(
    cli: &Cli,
    config: &Config,
    prompt: Option<String>,
) -> anyhow::Result<()> {
    use jsonrpsee::server::RpcModule;
    use jsonrpsee::types::{ErrorObject, Params};
    use okeanos::events::Event;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::mpsc;

    // Apply CLI overrides to config
    let (model_name, model_capabilities, generation_params) = apply_cli_overrides(cli, config)?;

    // Determine project root (CWD or --root)
    let project_root = cli
        .root
        .as_deref()
        .unwrap_or_else(|| std::path::Path::new("."));
    let project_root =
        std::fs::canonicalize(project_root).context("failed to resolve project root")?;

    // Determine CWD
    let cwd = std::env::current_dir().context("failed to get CWD")?;

    // Create session manager with rotation config (wrapped in Arc<Mutex> for shared access)
    let session_manager = Arc::new(Mutex::new(
        SessionManager::new_with_config(&project_root, config.rotation.clone())
            .context("failed to create session manager")?,
    ));

    // Handle resume or start new session
    let (session_id, restored_messages, restored_todos, resume_warnings) =
        if let Some(resume_id) = &cli.resume {
            eprintln!("Resuming session: {}", resume_id);
            // The new session's log starts with a copy of the resumed one's events.
            let resumed = session_manager
                .lock()
                .await
                .resume_session(resume_id, &cwd, &project_root)
                .context("failed to resume session")?;
            let (messages, todos) = replay_events(&resumed.events);
            for warning in &resumed.warnings {
                eprintln!("[WARN] Session load: {}", warning);
            }
            (resumed.id, messages, todos, resumed.warnings)
        } else {
            let session_id = session_manager
                .lock()
                .await
                .start_session(&cwd, &project_root)
                .context("failed to start session")?;
            (session_id, Vec::new(), TodoList::new(), Vec::new())
        };

    if cli.resume.is_some() {
        eprintln!("Session ID: {}", cli.resume.as_deref().unwrap_or(""));
    } else {
        eprintln!("Session ID: {}", session_id);
    }
    for warning in &resume_warnings {
        eprintln!("[WARN] {}", warning);
    }

    // Get the prompt from CLI
    let prompt = match (cli.resume.is_some(), prompt) {
        (true, Some(p)) => p,
        (true, None) => {
            eprintln!("Error: prompt is required in RPC mode even when resuming");
            std::process::exit(1);
        }
        (false, Some(p)) => p,
        (false, None) => {
            eprintln!("Error: prompt is required in RPC mode");
            std::process::exit(1);
        }
    };

    // Dry-run mode: show execution plan and exit
    if cli.dry_run {
        return run_dry_run(
            &prompt,
            &model_capabilities,
            &generation_params,
            &tools_list(),
        );
    }

    // Create headless config from CLI flags
    let headless_config = HeadlessConfig {
        approval_policy: match cli.approval_policy {
            okeanos::cli::ApprovalPolicy::Auto => okeanos::headless::ApprovalPolicy::Auto,
            okeanos::cli::ApprovalPolicy::Deny => okeanos::headless::ApprovalPolicy::Deny,
            okeanos::cli::ApprovalPolicy::Prompt => okeanos::headless::ApprovalPolicy::Prompt,
        },
        approval_timeout_sec: cli.approval_timeout_sec,
        json_output: false, // RPC mode doesn't print JSON to stdout
        rpc_mode: true,
    };

    // Create event channel for logging
    let (event_tx, event_rx) = okeanos::events::event_channel();

    // Create EventEmitter for shared event emission
    let event_emitter = EventEmitter::new(
        event_tx.clone(),
        headless_config.json_output,
        headless_config.rpc_mode,
    )
    .with_session(session_manager.clone());

    // Create snapshot store for git snapshots (enabled via config, CLI, or auto-detected .git dir)
    let snapshots_enabled = config
        .snapshots
        .as_ref()
        .and_then(|s| s.enabled)
        .unwrap_or(false)
        || cli.snapshots
        || project_root.join(".git").exists();

    let snapshot_store = if snapshots_enabled {
        Some(SnapshotStore::new(&project_root).context("failed to create snapshot store")?)
    } else {
        None
    };

    // Determine model tier from capabilities
    let model_tier = model_capabilities.tier;
    // Context-sized resources (tool set, memory, budgets); prompt style follows model_tier.
    let resource_tier = model_capabilities.resource_tier();
    let max_context = model_capabilities.max_context;

    // Determine context cap from config or capabilities
    let context_cap = config
        .context
        .as_ref()
        .and_then(|c| c.cap)
        .unwrap_or(model_capabilities.max_context)
        .max(1);

    let model = build_active_model(config, &model_name, &model_capabilities);

    // Build conversation with system prompt and context cap
    let memory_cfg = MemoryConfig::from_section(config.memory.as_ref());
    let project_ctx = ProjectContext::load(
        &project_root,
        &cwd,
        user_config_dir().as_deref(),
        resource_tier,
        &memory_cfg,
    );
    let (system_prompt, prompt_components) = build_system_prompt_with_context_components(
        model_tier,
        config.model.as_ref().and_then(|m| m.skills_dir.as_deref()),
        &project_ctx,
    )
    .context("failed to build system prompt")?;

    // Create cost tracker (always on; `[cost]` only adds limits)
    let cost_tracker = build_cost_tracker(config, &model_name, &model_capabilities);

    // Extract edit_format before model_capabilities is moved into Conversation
    let edit_format = model_capabilities.edit_format;

    let mut conversation = Conversation::with_system_prompt_components(
        system_prompt,
        context_cap,
        model_capabilities,
        prompt_components,
    );

    restore_messages(&mut conversation, restored_messages);

    // Create tool registry with tier-appropriate tools
    let todo_list = restored_todos;
    let mut tools =
        okeanos::tool::builtin_registry(model_tier, max_context, edit_format, &todo_list);

    register_memory_tool(&mut tools, &memory_cfg, resource_tier, &project_root);
    register_skill_tool(
        &mut tools,
        config.model.as_ref().and_then(|m| m.skills_dir.as_deref()),
        &project_root,
    );

    // Initialize MCP client and register discovered tools (feature-gated)
    #[cfg(feature = "mcp")]
    let _mcp_client = { init_mcp_client(&mut tools, config).await? };
    #[cfg(feature = "mcp")]
    let mcp_summary = match &_mcp_client {
        Some(client) => Some(client.summary().await),
        None => None,
    };
    #[cfg(not(feature = "mcp"))]
    let mcp_summary: Option<okeanos::events::McpSummary> = None;

    // Load agent registry for sub-agent delegation
    let agent_registry = Arc::new(
        config
            .load_agent_registry(Arc::new(tools.clone()))
            .context("failed to load agent registry")?,
    );

    // Build permission policy from config
    let allow_list = config
        .permissions
        .as_ref()
        .and_then(|p| p.allow_list.clone())
        .unwrap_or_else(|| vec!["todo".to_string()]);
    let policy = build_policy(config, cli, allow_list);

    // Channel for approval decisions to ReactLoop
    let (approval_tx, approval_rx) = mpsc::channel(16);

    // Channel for answers to the model's questions. The `answer` method resolves them;
    // `--approval-policy auto|deny` has no one to ask and resolves them as unavailable.
    let (answer_tx, answer_rx) = mpsc::channel(16);
    let pending_questions = okeanos::headless::PendingQuestions::follow(
        &event_tx,
        answer_tx.clone(),
        headless_config.approval_policy,
    );

    // Messages for the running turn (the `steer` method); the loop takes them between iterations.
    let steer_inbox = okeanos::harness::SteerInbox::default();

    // Channel for RPC approval responses
    let (rpc_approval_tx, mut rpc_approval_rx) = mpsc::channel::<Approval>(16);

    // Pending approval requests (for RPC approve/deny methods)
    let pending_approvals: Arc<
        tokio::sync::Mutex<std::collections::HashMap<String, okeanos::events::ApprovalRequest>>,
    > = Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new()));

    // Spawn approval request handler that forwards to RPC and handles policy
    let event_tx_for_approval = event_tx.clone();
    let pending_approvals_clone = pending_approvals.clone();
    let headless_config_clone = headless_config.clone();
    let event_emitter_clone = event_emitter.clone();
    let approval_tx_for_policy = approval_tx.clone();

    tokio::spawn(async move {
        let mut event_rx = event_tx_for_approval.subscribe();
        let (approval_req_tx, approval_req_rx) = mpsc::channel(16);

        // Forward ApprovalRequest events to a dedicated channel
        tokio::spawn(async move {
            while let Ok(event) = event_rx.recv().await {
                if let Event::ApprovalRequest(req) = event
                    && approval_req_tx.send(req).await.is_err()
                {
                    break;
                }
            }
        });

        // Handle approval requests based on policy
        let approval_handler = tokio::spawn(handle_headless_approvals(
            approval_req_rx,
            approval_tx_for_policy,
            headless_config_clone,
            event_emitter_clone,
        ));

        // Also handle RPC approve/deny responses
        let mut approval_handler = Some(approval_handler);
        loop {
            tokio::select! {
                approval = rpc_approval_rx.recv() => {
                    if let Some(approval) = approval {
                        let mut pending = pending_approvals_clone.lock().await;
                        if pending.remove(&approval.id).is_some() {
                            let _ = approval_tx.send(approval).await;
                        }
                    } else {
                        break;
                    }
                }
                _ = async {
                    if let Some(h) = approval_handler.take() {
                        h.await.ok();
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => break,
            }
        }
    });

    // Configure ReAct loop
    let react_config = ReactConfig {
        max_iterations: config.context.as_ref().and_then(|c| c.max_iterations),
        max_elapsed_sec: config.context.as_ref().and_then(|c| c.max_elapsed_sec),
        generation_params,
        fallback: config.react_fallback_config(),
        ..Default::default()
    };

    // Create and run the ReAct loop
    let event_tx_for_loop = event_tx.clone();
    let mut loop_ = ReactLoop::new(model, conversation, tools, react_config, event_tx_for_loop)
        .with_policy(policy)
        .with_hooks(build_hooks(config, &project_root))
        .with_approval_receiver(approval_rx)
        .with_answer_receiver(answer_rx)
        .with_steering(steer_inbox.clone())
        .with_project_root(project_root.clone())
        .with_compaction(okeanos::context::CompactionConfig::from_section(
            config.compaction.as_ref(),
        ))
        .with_verify(config.verify.as_ref())
        .with_checks(&config.checks)
        .with_model_overrides(config, &model_name)
        .with_mcp_summary(mcp_summary)
        .with_agent_registry(agent_registry.clone());

    if let Some(summarizer) = build_summarizer(config) {
        loop_ = loop_.with_summarizer_model(summarizer);
    }

    if let Some(store) = snapshot_store {
        loop_ = loop_.with_snapshot_store(store);
    }

    loop_ = loop_.with_cost_tracker(cost_tracker);

    let context_snapshot = Arc::new(std::sync::RwLock::new(loop_.context_breakdown()));
    loop_ = loop_.with_context_snapshot(context_snapshot.clone());

    // Build JSON-RPC module
    let mut rpc_module = RpcModule::new(());

    // Store session manager for RPC methods (already Arc<Mutex<SessionManager>>)
    let session_manager_arc = session_manager.clone();
    let pending_approvals_for_rpc = pending_approvals.clone();
    let rpc_approval_tx_for_rpc = rpc_approval_tx.clone();
    let loop_running = Arc::new(AtomicBool::new(true));
    let loop_running_for_rpc = loop_running.clone();
    let reasoning_control = loop_.reasoning_control();
    let reasoning_event_tx = event_tx.clone();

    let context_snapshot_for_rpc = context_snapshot.clone();
    rpc_module.register_async_method(
        "context",
        move |_params: Params, _ctx: Arc<()>, _ext: jsonrpsee::server::Extensions| {
            let snapshot = context_snapshot_for_rpc.clone();
            async move {
                let report = snapshot
                    .read()
                    .map_err(|_| {
                        ErrorObject::owned(-32000, "context estimate unavailable", None::<()>)
                    })?
                    .clone();
                Ok::<serde_json::Value, ErrorObject<'static>>(serde_json::json!(report))
            }
        },
    )?;

    rpc_module.register_async_method(
        "set_reasoning",
        move |params: Params, _ctx: Arc<()>, _ext: jsonrpsee::server::Extensions| {
            let control = reasoning_control.clone();
            let events = reasoning_event_tx.clone();
            async move {
                #[derive(serde::Deserialize)]
                struct SetReasoningParams {
                    level: String,
                }
                let params: SetReasoningParams = params.parse().map_err(|_| {
                    ErrorObject::owned(-32602, "expected { level: string }", None::<()>)
                })?;
                let status = control.set(&params.level).map_err(|error| {
                    ErrorObject::owned(-32602, error, None::<()>)
                })?;
                let message = if params.level == "default" {
                    "Thinking set to default.".to_string()
                } else {
                    format!("Thinking set to {}.", params.level)
                };
                let _ = events.send(Event::Log(okeanos::events::Log {
                    level: okeanos::events::LogLevel::Info,
                    message,
                }));
                if let Some(status) = status {
                    let _ = events.send(Event::Status(status));
                }
                Ok::<serde_json::Value, ErrorObject<'static>>(
                    serde_json::json!({"set": true, "reasoning": if params.level == "default" { None } else { Some(params.level) }}),
                )
            }
        },
    )?;

    // RPC method: approve
    rpc_module.register_async_method(
        "approve",
        move |_params: Params, _ctx: Arc<()>, _ext: jsonrpsee::server::Extensions| {
            let approval_tx = rpc_approval_tx_for_rpc.clone();
            let pending = pending_approvals_for_rpc.clone();
            async move {
                // In a real implementation, we'd extract approval ID from params
                // For now, approve the most recent pending request
                let mut pending_guard = pending.lock().await;
                if let Some((id, _req)) = pending_guard.iter().next() {
                    let id = id.clone();
                    pending_guard.remove(&id);
                    let approval = Approval {
                        id,
                        decision: ApprovalDecision::Allow,
                    };
                    let _ = approval_tx.send(approval).await;
                    Ok::<serde_json::Value, ErrorObject<'static>>(
                        serde_json::json!({"approved": true}),
                    )
                } else {
                    Ok::<serde_json::Value, ErrorObject<'static>>(
                        serde_json::json!({"approved": false, "error": "no pending approval"}),
                    )
                }
            }
        },
    )?;

    // RPC method: deny
    let pending_approvals_for_deny = pending_approvals.clone();
    let rpc_approval_tx_for_deny = rpc_approval_tx.clone();
    rpc_module.register_async_method(
        "deny",
        move |_params: Params, _ctx: Arc<()>, _ext: jsonrpsee::server::Extensions| {
            let approval_tx = rpc_approval_tx_for_deny.clone();
            let pending = pending_approvals_for_deny.clone();
            async move {
                let mut pending_guard = pending.lock().await;
                if let Some((id, _req)) = pending_guard.iter().next() {
                    let id = id.clone();
                    pending_guard.remove(&id);
                    let approval = Approval {
                        id,
                        decision: ApprovalDecision::Deny,
                    };
                    let _ = approval_tx.send(approval).await;
                    Ok::<serde_json::Value, ErrorObject<'static>>(
                        serde_json::json!({"denied": true}),
                    )
                } else {
                    Ok::<serde_json::Value, ErrorObject<'static>>(
                        serde_json::json!({"denied": false, "error": "no pending approval"}),
                    )
                }
            }
        },
    )?;

    // RPC method: answer (resolve an open question of the model's `ask` tool)
    let pending_questions_for_answer = pending_questions.clone();
    let answer_tx_for_rpc = answer_tx.clone();
    rpc_module.register_async_method(
        "answer",
        move |params: Params, _ctx: Arc<()>, _ext: jsonrpsee::server::Extensions| {
            let pending = pending_questions_for_answer.clone();
            let answer_tx = answer_tx_for_rpc.clone();
            async move {
                let params: okeanos::headless::AnswerParams = params
                    .parse()
                    .map_err(|_| ErrorObject::owned(-32600, "invalid answer params", None::<()>))?;
                match pending.resolve(params).await {
                    Ok(answer) => {
                        let id = answer.id.clone();
                        let _ = answer_tx.send(answer).await;
                        Ok::<serde_json::Value, ErrorObject<'static>>(
                            serde_json::json!({"answered": true, "id": id}),
                        )
                    }
                    Err(error) => Ok(serde_json::json!({"answered": false, "error": error})),
                }
            }
        },
    )?;

    // RPC method: steer (send a message to the running turn)
    rpc_module.register_async_method(
        "steer",
        move |params: Params, _ctx: Arc<()>, _ext: jsonrpsee::server::Extensions| {
            let inbox = steer_inbox.clone();
            async move {
                let params: okeanos::headless::SteerParams = params
                    .parse()
                    .map_err(|_| ErrorObject::owned(-32600, "invalid steer params", None::<()>))?;
                Ok::<serde_json::Value, ErrorObject<'static>>(params.apply(&inbox))
            }
        },
    )?;

    // RPC method: list_questions (open questions, oldest first)
    let pending_questions_for_list = pending_questions.clone();
    rpc_module.register_async_method(
        "list_questions",
        move |_params: Params, _ctx: Arc<()>, _ext: jsonrpsee::server::Extensions| {
            let pending = pending_questions_for_list.clone();
            async move {
                Ok::<serde_json::Value, ErrorObject<'static>>(
                    serde_json::json!({"questions": pending.list().await}),
                )
            }
        },
    )?;

    // RPC method: get_status
    let session_mgr = session_manager_arc.clone();
    let loop_running_for_status = loop_running_for_rpc.clone();
    rpc_module.register_async_method(
        "get_status",
        move |_params: Params, _ctx: Arc<()>, _ext: jsonrpsee::server::Extensions| {
            let session_mgr = session_mgr.clone();
            let loop_running = loop_running_for_status.clone();
            async move {
                let session_mgr = session_mgr.lock().await;
                let sessions = session_mgr.list_sessions().unwrap_or_default();
                Ok::<serde_json::Value, ErrorObject<'static>>(serde_json::json!({
                    "sessions": sessions.len(),
                    "running": loop_running.load(Ordering::Relaxed),
                }))
            }
        },
    )?;

    // RPC method: list_sessions
    let session_mgr = session_manager_arc.clone();
    rpc_module.register_async_method(
        "list_sessions",
        move |_params: Params, _ctx: Arc<()>, _ext: jsonrpsee::server::Extensions| {
            let session_mgr = session_mgr.clone();
            async move {
                let session_mgr = session_mgr.lock().await;
                let sessions = session_mgr.list_sessions().unwrap_or_default();
                Ok::<serde_json::Value, ErrorObject<'static>>(
                    serde_json::json!({"sessions": sessions}),
                )
            }
        },
    )?;

    // RPC method: resume
    let session_mgr = session_manager_arc.clone();
    rpc_module.register_async_method(
        "resume",
        move |params: Params, _ctx: Arc<()>, _ext: jsonrpsee::server::Extensions| {
            let session_mgr = session_mgr.clone();
            async move {
                let session_id = params
                    .parse::<String>()
                    .map_err(|_| ErrorObject::owned(-32600, "session_id required", None::<()>))?;
                let session_mgr = session_mgr.lock().await;
                let restored = session_mgr.load_session(&session_id).map_err(|e| {
                    ErrorObject::owned(-32000, format!("failed to load session: {}", e), None::<()>)
                })?;
                let (messages, todos) = replay_events(&restored.1);
                Ok::<serde_json::Value, ErrorObject<'static>>(serde_json::json!({
                    "messages": messages.len(),
                    "todos": todos.list().len(),
                }))
            }
        },
    )?;

    // Start the ReAct loop in background
    let loop_handle = tokio::spawn(async move {
        let result = loop_.run(prompt).await;
        loop_running.store(false, Ordering::Relaxed);
        result
    });

    // Build and start JSON-RPC server over TCP (stdio transport not available in jsonrpsee 0.24)
    let server = ServerBuilder::default()
        .build("127.0.0.1:0")
        .await
        .context("failed to build RPC server")?;

    let addr = server.local_addr().context("failed to get local addr")?;
    eprintln!("RPC server listening on {}", addr);

    let server_handle = server.start(rpc_module);

    // Log events to the session; stop only after the loop's last events are written.
    let (logger_stop_tx, logger_stop_rx) = tokio::sync::oneshot::channel();
    let logger = tokio::spawn(log_events_until(
        event_rx,
        session_manager_arc.clone(),
        logger_stop_rx,
    ));

    // Wait for the loop to complete
    let _ = loop_handle.await;
    let _ = logger_stop_tx.send(());
    let _ = logger.await;

    // Shutdown RPC server
    server_handle.stop()?;

    // Flush session log
    let mut session_mgr = session_manager_arc.lock().await;
    session_mgr.end_session().context("failed to end session")?;

    Ok(())
}

/// Run in JSON-RPC mode over stdio (stub when rpc feature is disabled).
#[cfg(not(feature = "rpc"))]
pub(crate) async fn run_rpc(
    _cli: &Cli,
    _config: &Config,
    _prompt: Option<String>,
) -> anyhow::Result<()> {
    anyhow::bail!("RPC mode requires the 'rpc' feature. Compile with --features rpc.");
}
