use crate::prelude::*;

#[cfg(feature = "tui")]
mod tabs;

pub(crate) async fn run_interactive(
    cli: &Cli,
    config: &Config,
    prompt: Option<String>,
    startup_warning: Option<String>,
) -> anyhow::Result<()> {
    #[cfg(feature = "tui")]
    {
        run_interactive_tui(cli, config, prompt, startup_warning).await
    }
    #[cfg(not(feature = "tui"))]
    {
        let _ = apply_cli_overrides(cli, config)?;
        let _ = prompt;
        let _ = startup_warning;
        Err::<(), anyhow::Error>(
            okeanos::HarnessError::UnsupportedMode(
                "interactive TUI (compile with --features tui)".into(),
            )
            .into(),
        )
        .context("interactive mode requires the 'tui' feature")
    }
}

#[cfg(feature = "tui")]
pub(crate) async fn run_interactive_tui(
    cli: &Cli,
    config: &Config,
    prompt: Option<String>,
    startup_warning: Option<String>,
) -> anyhow::Result<()> {
    use okeanos::ui::ThemeVariant;

    // Apply CLI overrides to config
    let (model_name, model_capabilities, generation_params) = if startup_warning.is_some() {
        let caps = config.to_model_capabilities(None);
        let params = caps.default_generation_params();
        ("unavailable-model".to_string(), caps, params)
    } else {
        apply_cli_overrides(cli, config)?
    };

    // Determine project root (CWD or --root)
    let project_root = cli
        .root
        .as_deref()
        .unwrap_or_else(|| std::path::Path::new("."));
    let project_root =
        std::fs::canonicalize(project_root).context("failed to resolve project root")?;

    // Determine CWD
    let mut cwd = if cli.root.is_some() {
        project_root.clone()
    } else {
        std::env::current_dir().context("failed to get CWD")?
    };

    // Create session manager with rotation config
    let mut session_manager =
        SessionManager::new_with_config(&project_root, config.rotation.clone())
            .context("failed to create session manager")?;

    // Handle resume or start new session
    let (session_id, restored_messages, restored_todos, restored_events, resume_warnings) =
        if let Some(resume_id) = &cli.resume {
            // Resume existing session
            eprintln!("Resuming session: {}", resume_id);
            let (header, _, _) = session_manager.load_session(resume_id)?;
            cwd = std::fs::canonicalize(&header.cwd)
                .context("session workspace is missing; restore its worktree before resuming")?;
            // The new session's log starts with a copy of the resumed one's events.
            let resumed = session_manager
                .resume_session(resume_id, &cwd, &project_root)
                .context("failed to resume session")?;

            // Replay events to restore state (conversation + todos)
            let (messages, todos) = replay_events(&resumed.events);

            // Print any warnings from loading
            for warning in &resumed.warnings {
                eprintln!("[WARN] Session load: {}", warning);
            }

            (
                resumed.id,
                messages,
                todos,
                resumed.events,
                resumed.warnings,
            )
        } else {
            // Start new session
            let session_id = session_manager
                .start_session(&cwd, &project_root)
                .context("failed to start session")?;

            (
                session_id,
                Vec::new(),
                TodoList::new(),
                Vec::new(),
                Vec::new(),
            )
        };

    // Print resume warnings
    for warning in &resume_warnings {
        eprintln!("[WARN] {}", warning);
    }

    // Wrap session manager in Arc<Mutex> for sharing with TUI
    let session_manager = std::sync::Arc::new(tokio::sync::Mutex::new(session_manager));

    // Get the prompt from CLI (for initial prompt if provided)
    let initial_prompt = match (cli.resume.is_some(), prompt) {
        (true, Some(p)) => p,
        (true, None) => String::new(), // Resume restores history; no auto-submitted prompt
        (false, Some(p)) => p,
        (false, None) => String::new(), // No initial prompt - wait for user input in TUI
    };

    // Dry-run mode: show execution plan and exit
    if cli.dry_run {
        return run_dry_run(
            &initial_prompt,
            &model_capabilities,
            &generation_params,
            &tools_list(),
        );
    }

    // Create snapshot store for git snapshots (enabled via config, CLI, or auto-detected .git dir)
    let snapshots_enabled = config
        .snapshots
        .as_ref()
        .and_then(|s| s.enabled)
        .unwrap_or(false)
        || cli.snapshots
        || project_root.join(".git").exists();

    let snapshot_store = if snapshots_enabled {
        Some(
            SnapshotStore::for_session(&cwd, &session_id)
                .context("failed to create snapshot store")?,
        )
    } else {
        None
    };

    let model = interactive_startup_model(
        config,
        &model_name,
        &model_capabilities,
        startup_warning.is_some(),
    );

    // Check provider configuration status for welcome screen
    let provider_configured = !okeanos::ui::components::ModelSource::from_config(config).is_empty();
    let configured_model = config.model.as_ref().and_then(|m| m.name.clone());

    // Create cost tracker (always on; `[cost]` only adds limits)
    let cost_tracker = build_cost_tracker(config, &model_name, &model_capabilities);

    let mut model_tools = InteractiveModelTools {
        todos: restored_todos,
        names: Vec::new(),
    };
    let settings = interactive_model_settings(
        config,
        model_capabilities,
        generation_params,
        &cwd,
        &cwd,
        &model_tools.todos,
    )?;
    let okeanos::harness::react::ProviderModelSettings {
        mut conversation,
        tools,
        generation_params,
    } = settings;
    #[cfg(feature = "mcp")]
    let mut tools = tools;
    restore_messages(&mut conversation, restored_messages);
    model_tools.names = tools.names();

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

    // Build permission policy from config (global + project allow-list).
    let allow_list = config
        .permissions
        .as_ref()
        .and_then(|p| p.allow_list.clone())
        .unwrap_or_else(|| vec!["todo".to_string()]);
    let policy = build_policy(config, cli, allow_list);
    let permission_mode = policy.mode_handle();

    // Configure ReAct loop from config + CLI overrides
    let react_config = ReactConfig {
        max_iterations: config.context.as_ref().and_then(|c| c.max_iterations),
        max_elapsed_sec: config.context.as_ref().and_then(|c| c.max_elapsed_sec),
        generation_params,
        fallback: config.react_fallback_config(),
        ..Default::default()
    };

    // Create the TUI app
    let theme_variant = config
        .ui
        .as_ref()
        .and_then(|u| u.theme.as_deref())
        .and_then(|t| t.parse::<ThemeVariant>().ok())
        .unwrap_or(ThemeVariant::Dark);

    #[cfg(feature = "markdown")]
    let render_mode = config
        .ui
        .as_ref()
        .and_then(|u| u.markdown_render.as_deref())
        .and_then(|m| m.parse::<RenderMode>().ok())
        .unwrap_or(RenderMode::Auto);

    #[cfg(feature = "markdown")]
    let mut tui_app = TerminalApp::new(
        theme_variant,
        Some(session_manager.clone()),
        snapshots_enabled,
        render_mode,
    )
    .context("failed to create TUI app")?;

    #[cfg(not(feature = "markdown"))]
    let mut tui_app = TerminalApp::new(
        theme_variant,
        Some(session_manager.clone()),
        snapshots_enabled,
    )
    .context("failed to create TUI app")?;

    tui_app.set_workspace(cwd.clone(), None);

    // Set provider/model configuration status for welcome screen
    let show_thinking = config
        .ui
        .as_ref()
        .and_then(|u| u.show_thinking.as_deref())
        .and_then(|m| {
            m.parse::<okeanos::ui::components::conversation::ShowThinking>()
                .ok()
        })
        .unwrap_or_default();
    tui_app.conversation.set_show_thinking(show_thinking);
    if cli.resume.is_some() {
        tui_app.show_restored_session(
            &restored_events,
            model_tools
                .todos
                .list()
                .into_iter()
                .map(|item| okeanos::events::Todo {
                    id: item.id,
                    title: item.title,
                    done: item.done,
                })
                .collect(),
        );
    }
    tui_app.set_permission_mode(permission_mode);
    tui_app.set_current_model(&model_name);
    let config_root = cli.root.clone();
    let config_root_for_providers = config_root.clone();
    tui_app.set_model_sources(Arc::new(move || {
        Config::load_raw(config_root.as_deref())
            .map(|c| okeanos::ui::components::ModelSource::from_config(&c))
            .unwrap_or_default()
    }));
    tui_app.set_providers_loader(Arc::new(move || {
        let config = Config::load_raw(config_root_for_providers.as_deref()).unwrap_or_default();
        let mut providers: Vec<_> = config
            .providers
            .iter()
            .map(|(name, section)| {
                let kind = section.kind.clone().unwrap_or_else(|| "default".into());
                let base_url = section
                    .base_url
                    .clone()
                    .unwrap_or_else(|| "default".to_string());
                let api_key = section.api_key.as_deref().unwrap_or("");
                let label = section.label.clone();
                okeanos::ui::components::ConfiguredProviderInfo {
                    name: name.clone(),
                    kind,
                    base_url,
                    has_api_key: !api_key.is_empty(),
                    label,
                }
            })
            .collect();
        providers.sort_by_key(|p| p.name.clone());
        providers
    }));
    tui_app.set_config_status(provider_configured, configured_model);
    let skip_welcome = !initial_prompt.is_empty() || cli.resume.is_some();
    if skip_welcome {
        tui_app.welcome_screen.hide();
    } else if let Some(user_dir) = okeanos::context::memory::user_config_dir() {
        if let Err(error) = tui_app.welcome_screen.prepare_startup(&user_dir, false) {
            tracing::warn!(%error, "Could not save welcome state; the introduction may appear again");
        }
    } else {
        tracing::warn!("Could not find the user config directory to save welcome state");
    }

    // Get the approval receiver from the TUI app for the ReAct loop
    let approval_rx = tui_app
        .take_approval_receiver()
        .context("approval receiver not available")?;
    let answer_rx = tui_app
        .take_answer_receiver()
        .context("answer receiver not available")?;

    // Get the composer receiver for user prompts (text + attached images)
    let composer_rx = tui_app
        .take_composer_receiver()
        .context("composer receiver not available")?;

    // Create the ReAct loop with policy + approval wiring. It emits on the TUI's own event
    // channel, so everything it reports reaches the panels and the session log.
    // Note: We don't use with_session() here because we need the session_manager
    // in run_tui_and_loop to call end_session() on exit. Instead, we manually
    // log events to the session_manager in run_tui_and_loop.
    let mut loop_ = ReactLoop::new(
        model,
        conversation,
        tools,
        react_config,
        tui_app.event_sender(),
    )
    .with_policy(policy)
    .with_hooks(build_hooks(config, &cwd))
    .with_approval_receiver(approval_rx)
    .with_answer_receiver(answer_rx)
    .with_steering(tui_app.steer_inbox())
    .with_project_root(cwd.clone())
    .with_workspace_scope(tabs::workspace_scope(config, &cwd)?)
    .with_compaction(okeanos::context::CompactionConfig::from_section(
        config.compaction.as_ref(),
    ))
    .with_verify(config.verify.as_ref())
    .with_checks(&config.checks)
    .with_model_overrides(config, &model_name)
    .with_mcp_summary(mcp_summary)
    .with_agent_registry(agent_registry.clone());

    tui_app.set_reasoning_options(
        &model_name,
        loop_.reasoning_levels(),
        loop_.reasoning_level().map(|level| level.to_string()),
    );

    if let Some(summarizer) = build_summarizer(config) {
        loop_ = loop_.with_summarizer_model(summarizer);
    }

    if let Some(store) = snapshot_store {
        loop_ = loop_.with_snapshot_store(store);
    }

    loop_ = loop_.with_cost_tracker(cost_tracker);

    let context_snapshot = Arc::new(std::sync::RwLock::new(loop_.context_breakdown()));
    loop_ = loop_.with_context_snapshot(context_snapshot.clone());
    tui_app.set_context_snapshot(context_snapshot);

    // Run the combined TUI + ReAct loop (single task). A prompt given on the command line
    // is submitted like one typed into the composer, so the UI is live while it runs.
    let initial_prompt = (!initial_prompt.is_empty()).then_some(initial_prompt);
    tabs::run(
        cli,
        config,
        project_root,
        tui_app,
        loop_,
        composer_rx,
        session_manager,
        (initial_prompt, startup_warning),
        model_tools,
    )
    .await
}

#[cfg(feature = "tui")]
struct InteractiveModelTools {
    todos: TodoList,
    names: Vec<String>,
}

#[cfg(feature = "tui")]
fn interactive_model_settings(
    config: &Config,
    caps: ModelCapabilities,
    generation_params: GenerationParams,
    project_root: &std::path::Path,
    cwd: &std::path::Path,
    todos: &TodoList,
) -> anyhow::Result<okeanos::harness::react::ProviderModelSettings> {
    let memory_cfg = MemoryConfig::from_section(config.memory.as_ref());
    let resource_tier = caps.resource_tier();
    let skills_dir = config.model.as_ref().and_then(|m| m.skills_dir.as_deref());
    let project_ctx = ProjectContext::load(
        project_root,
        cwd,
        user_config_dir().as_deref(),
        resource_tier,
        &memory_cfg,
    );
    let (prompt, components) =
        build_system_prompt_with_context_components(caps.tier, skills_dir, &project_ctx)
            .context("failed to build system prompt")?;
    let context_cap = config
        .context
        .as_ref()
        .and_then(|c| c.cap)
        .unwrap_or(caps.max_context)
        .max(1);
    let mut tools =
        okeanos::tool::builtin_registry(caps.tier, caps.max_context, caps.edit_format, todos);
    tools.rebind_workspace_scope(tabs::workspace_scope(config, cwd)?);
    register_memory_tool(&mut tools, &memory_cfg, resource_tier, project_root);
    register_skill_tool(&mut tools, skills_dir, project_root);
    Ok(okeanos::harness::react::ProviderModelSettings {
        conversation: Conversation::with_system_prompt_components(
            prompt,
            context_cap,
            caps,
            components,
        ),
        tools,
        generation_params,
    })
}

#[cfg(feature = "tui")]
fn interactive_startup_model(
    config: &Config,
    name: &str,
    caps: &ModelCapabilities,
    recovering: bool,
) -> Arc<ActiveModel> {
    if recovering {
        Arc::new(ActiveModel::Unavailable(caps.clone()))
    } else {
        build_active_model(config, name, caps)
    }
}

#[cfg(all(test, feature = "tui"))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn recovery_never_builds_a_provider_with_guessed_capabilities() {
        let config = Config {
            providers: std::collections::HashMap::from([(
                "default".into(),
                okeanos::config::ProviderSection {
                    base_url: Some("https://example.invalid/v1".into()),
                    api_key: Some("test-key".into()),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        };
        let caps = ModelCapabilities::default();
        let normal = interactive_startup_model(&config, "default/some-model", &caps, false);
        assert!(!normal.is_mock());
        assert!(!normal.is_unavailable());
        let recovery = interactive_startup_model(&config, "default/unavailable-model", &caps, true);
        assert!(recovery.is_unavailable());
        let params = GenerationParams::default();
        assert!(matches!(
            recovery.complete(&[], &params, None).await,
            Err(ModelError::MissingCapability(_))
        ));
        assert!(matches!(
            recovery.stream(&[], &params, None).await,
            Err(ModelError::MissingCapability(_))
        ));
    }

    #[test]
    fn saved_provider_uses_restart_settings_before_the_first_prompt() {
        use clap::Parser;
        use okeanos::events::Event;
        use okeanos::model::ModelTier;

        let cli = Cli::parse_from(["okeanos"]);
        let config = Config {
            model: Some(okeanos::config::ModelSection {
                name: Some("default/fixture-chat".into()),
                ..Default::default()
            }),
            providers: std::collections::HashMap::from([(
                "default".into(),
                okeanos::config::ProviderSection {
                    base_url: Some("https://example.invalid/v1".into()),
                    api_key: Some("test-key".into()),
                    ..Default::default()
                },
            )]),
            models: [(
                "fixture-chat".into(),
                okeanos::config::ModelOverride {
                    max_context: Some(64_000),
                    max_output: Some(8192),
                    tool_calling: Some(true),
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        };
        let cwd = std::env::current_dir().unwrap();
        let todos = TodoList::new();
        let todo = todos.add("keep this todo".into());
        let initial = Config::default().to_model_capabilities(None);
        let mut state = interactive_model_settings(
            &Config::default(),
            initial.clone(),
            initial.default_generation_params(),
            &cwd,
            &cwd,
            &todos,
        )
        .unwrap();
        assert_eq!(state.conversation.tier(), ModelTier::Frontier);
        state
            .conversation
            .add_user_message("keep this history".into())
            .unwrap();
        let mut model_tools = InteractiveModelTools {
            names: state.tools.names(),
            todos,
        };
        let (tx, mut events) = tokio::sync::broadcast::channel(8);
        let mut loop_ = ReactLoop::new(
            Arc::new(ActiveModel::Unavailable(initial)),
            state.conversation,
            state.tools,
            ReactConfig {
                generation_params: state.generation_params,
                ..Default::default()
            },
            tx,
        )
        .with_project_root(cwd.clone())
        .with_agent_registry(Arc::new(
            config
                .load_agent_registry(Arc::new(ToolRegistry::new()))
                .unwrap(),
        ));

        let (_name, caps, params) = apply_cli_overrides(&cli, &config).unwrap();
        assert_eq!(caps.tier, ModelTier::Mid);
        let expected =
            interactive_model_settings(&config, caps, params, &cwd, &cwd, &model_tools.todos)
                .unwrap();
        apply_saved_provider(&cli, &config, &mut loop_, &mut model_tools).unwrap();

        assert!(!loop_.model().is_mock());
        assert!(!loop_.model().is_unavailable());
        let Event::Status(status) = events.try_recv().unwrap() else {
            panic!("provider reload must emit updated status before any prompt");
        };
        assert_eq!(status.model, "fixture-chat");
        assert_eq!(status.tier, Some(ModelTier::Mid));
        assert_eq!(
            status.tier_source,
            Some(okeanos::events::ModelTierSource::Classifier)
        );
        assert_eq!(status.context.unwrap().cap_tokens, 64_000);
        assert_eq!(
            loop_.conversation().system_prompt(),
            expected.conversation.system_prompt()
        );
        assert_eq!(
            loop_.config().generation_params.max_tokens,
            expected.generation_params.max_tokens
        );
        assert_eq!(
            loop_.config().generation_params.temperature,
            expected.generation_params.temperature
        );
        assert_eq!(
            loop_.conversation().messages()[0].content,
            "keep this history"
        );
        assert_eq!(model_tools.todos.get(&todo.id).unwrap().title, todo.title);
        assert_eq!(model_tools.names, expected.tools.names());
        assert!(loop_.tools().has("agent"));
        assert!(loop_.tools().has("todo"));
    }

    #[test]
    fn restoring_a_session_swaps_the_whole_conversation() {
        use okeanos::events::{Event, Message, MessageRole, ToolResult};

        let cwd = std::env::current_dir().unwrap();
        let todos = TodoList::new();
        todos.add("old todo".into());
        let caps = Config::default().to_model_capabilities(None);
        let mut state = interactive_model_settings(
            &Config::default(),
            caps.clone(),
            caps.default_generation_params(),
            &cwd,
            &cwd,
            &todos,
        )
        .unwrap();
        state
            .conversation
            .add_user_message("old question".into())
            .unwrap();
        let system_prompt = state.conversation.system_prompt().to_string();
        let model_tools = InteractiveModelTools {
            names: state.tools.names(),
            todos,
        };
        let (tx, mut events) = tokio::sync::broadcast::channel(8);
        let mut loop_ = ReactLoop::new(
            Arc::new(ActiveModel::Unavailable(caps)),
            state.conversation,
            state.tools,
            ReactConfig {
                generation_params: state.generation_params,
                ..Default::default()
            },
            tx,
        );

        let message = |role, content: &str| {
            Event::Message(Message {
                role,
                content: content.into(),
                tool_calls: None,
                tool_call_id: None,
                ts: 0,
                thinking: None,
                extras: Default::default(),
            })
        };
        let session = vec![
            message(MessageRole::User, "restored question"),
            message(MessageRole::Assistant, "restored answer"),
            Event::ToolResult(ToolResult {
                id: "t1".into(),
                name: "todo".into(),
                args: serde_json::json!({"action": "add", "title": "restored todo"}),
                output:
                    serde_json::json!({"id": "todo-1", "title": "restored todo", "done": false})
                        .to_string(),
                ok: true,
                duration_ms: 0,
                truncated: false,
                exit_code: None,
                timed_out: false,
                cancelled: false,
                images: Vec::new(),
            }),
        ];
        let (messages, restored_todos) = replay_events(&session);

        let left_out = apply_restored_history(&mut loop_, &model_tools, messages, &restored_todos);

        assert_eq!(left_out, 0);
        let history: Vec<&str> = loop_
            .conversation()
            .messages()
            .iter()
            .map(|m| m.content.as_str())
            .collect();
        assert_eq!(history, ["restored question", "restored answer"]);
        assert_eq!(
            loop_.conversation().system_prompt(),
            system_prompt,
            "the system prompt stays"
        );
        let titles: Vec<String> = model_tools
            .todos
            .list()
            .into_iter()
            .map(|t| t.title)
            .collect();
        assert_eq!(
            titles,
            ["restored todo"],
            "the todo tool's list was replaced"
        );
        let mut status = None;
        while let Ok(event) = events.try_recv() {
            if let Event::Status(s) = event {
                status = Some(s);
            }
        }
        assert!(status.is_some(), "restoring emits a status event");
    }
}

/// Replace the loop's history and the shared todo list with a restored session's. Returns how
/// many messages did not fit under the context cap.
#[cfg(all(test, feature = "tui"))]
fn apply_restored_history(
    loop_: &mut okeanos::harness::react::ReactLoop<ActiveModel>,
    model_tools: &InteractiveModelTools,
    messages: Vec<okeanos::events::Message>,
    todos: &TodoList,
) -> usize {
    // The todo list first: the loop copies it into its compaction state.
    model_tools.todos.replace(todos.list());
    loop_.restore_history(messages)
}

/// Frame interval of the TUI loop.
#[cfg(feature = "tui")]
const FRAME: std::time::Duration = std::time::Duration::from_millis(16);

/// One UI frame: handle all pending terminal input, apply harness events, append them to
/// the session log, finish a completed turn and redraw. It never waits, so it is safe
/// to call between polls of a running turn.
#[cfg(feature = "tui")]
async fn pump_ui(
    tui_app: &mut okeanos::ui::TerminalApp,
    log_rx: &mut tokio::sync::broadcast::Receiver<okeanos::events::Event>,
    session_manager: &std::sync::Arc<tokio::sync::Mutex<okeanos::session::log::SessionManager>>,
) -> anyhow::Result<()> {
    use crossterm::event::{Event as Term, KeyEventKind, poll, read};

    // Everything that arrived since the last frame (a burst of keys is a paste).
    while poll(std::time::Duration::ZERO)? {
        match read()? {
            // Keep paste-key releases: Windows Terminal may swallow Ctrl+V press when the
            // clipboard is image-only and only deliver the key-up.
            Term::Key(key)
                if key.kind != KeyEventKind::Release
                    || okeanos::ui::clipboard::is_paste_key(key) =>
            {
                tui_app.handle_key(key).await?;
            }
            Term::Mouse(mouse) => tui_app.handle_mouse(mouse).await,
            Term::Paste(text) => tui_app.handle_paste(&text),
            Term::Resize(w, h) => tui_app.handle_resize(w, h)?,
            _ => {}
        }
    }

    tui_app.process_pending().await;

    // Append events to the session log, in order.
    {
        use tokio::sync::broadcast::error::TryRecvError;
        let mut sm = session_manager.lock().await;
        loop {
            match log_rx.try_recv() {
                Ok(event) => {
                    sm.log_event(event)
                        .context("failed to append session event")?;
                }
                Err(TryRecvError::Lagged(count)) => {
                    anyhow::bail!("session log lagged by {count} events")
                }
                Err(_) => break,
            }
        }
    }

    if tui_app.is_turn_in_progress() && tui_app.pending_decision().is_some() {
        tui_app.on_turn_complete().await;
    }

    tui_app.tick();

    // Render - extract values to avoid borrow issues
    let theme = tui_app.theme_manager.current();
    let mut layout = tui_app.layout.clone();
    if !tui_app.tab_labels.is_empty() {
        layout.conversation.y = layout.conversation.y.saturating_add(1);
        layout.conversation.height = layout.conversation.height.saturating_sub(1);
        if let Some(rail) = &mut layout.right_rail {
            rail.y = rail.y.saturating_add(1);
            rail.height = rail.height.saturating_sub(1);
        }
    }
    let welcome_screen = &tui_app.welcome_screen;
    let approval_modal = &tui_app.approval_modal;
    let question_card = &tui_app.question_card;
    let command_palette = &tui_app.command_palette;

    tui_app.terminal.draw(|frame| {
        okeanos::ui::TerminalApp::render_ui(
            frame,
            &layout,
            &mut tui_app.header,
            &mut tui_app.conversation,
            &mut tui_app.todo_panel,
            &mut tui_app.fleet_view,
            &mut tui_app.status_bar,
            &mut tui_app.log_tail,
            approval_modal,
            question_card,
            command_palette,
            &mut tui_app.input_composer,
            welcome_screen,
            &tui_app.config_modal,
            &tui_app.model_picker,
            &tui_app.reasoning_picker,
            &tui_app.tier_picker,
            &tui_app.sessions_picker,
            &mut tui_app.report_viewer,
            &theme,
            Some((&tui_app.tab_labels, tui_app.selected_tab)),
        );
        if let Some(dialog) = &tui_app.tab_dialog {
            dialog.render(frame.area(), frame.buffer_mut(), &theme);
        }
    })?;
    Ok(())
}

/// Rebuild the model from the configuration just saved in the setup modal and switch the
/// running loop to it. Conversation history is kept.
#[cfg(feature = "tui")]
async fn reload_provider(
    cli: &Cli,
    loop_: &mut okeanos::harness::react::ReactLoop<ActiveModel>,
    tui_app: &mut okeanos::ui::TerminalApp,
    model_tools: &mut InteractiveModelTools,
) {
    use okeanos::events::LogLevel;

    let result = (|| {
        let config = Config::load_raw(cli.root.as_deref())?;
        config.validate()?;
        apply_saved_provider(cli, &config, loop_, model_tools)
    })();
    match result {
        Ok(name) => {
            tui_app.set_current_model(&name);
            tui_app.set_reasoning_options(
                &name,
                loop_.reasoning_levels(),
                loop_.reasoning_level().map(|level| level.to_string()),
            );
            tui_app
                .emit_log(LogLevel::Info, format!("Now using {name}."))
                .await;
        }
        Err(error) => {
            tui_app
                .emit_log(
                    LogLevel::Error,
                    format!("Saved, but the provider did not reload: {error:#}"),
                )
                .await;
        }
    }
}

#[cfg(feature = "tui")]
fn apply_saved_provider(
    cli: &Cli,
    config: &Config,
    loop_: &mut ReactLoop<ActiveModel>,
    model_tools: &mut InteractiveModelTools,
) -> anyhow::Result<String> {
    let (name, caps, params) = apply_cli_overrides(cli, config)?;
    let missing = config.missing_required_model_capabilities(&name);
    anyhow::ensure!(
        missing.is_empty(),
        "model '{name}' is missing {}",
        missing.join(" and ")
    );
    let model = build_active_model(config, &name, &caps);
    anyhow::ensure!(!model.is_mock(), "no usable provider (is an API key set?)");
    let cwd = loop_
        .project_root()
        .cloned()
        .map(Ok)
        .unwrap_or_else(std::env::current_dir)
        .context("failed to get session CWD")?;
    let root = loop_
        .project_root()
        .map_or(cwd.as_path(), |path| path.as_path());
    let settings =
        interactive_model_settings(config, caps, params, root, &cwd, &model_tools.todos)?;
    loop_.reload_provider_model(model, settings, config, &name, &mut model_tools.names);
    Ok(name)
}

/// Switch the running loop to `name` (`model` or `<provider>/<model>`) picked with `/model`.
/// Update this session and persist the last-used default. History is kept.
#[cfg(feature = "tui")]
async fn switch_model(
    cli: &Cli,
    loop_: &mut okeanos::harness::react::ReactLoop<ActiveModel>,
    tui_app: &mut okeanos::ui::TerminalApp,
    model_tools: &mut InteractiveModelTools,
    name: &str,
) -> Option<(String, okeanos::model::ModelTier)> {
    use okeanos::events::LogLevel;

    let outcome = Config::load_raw(cli.root.as_deref())
        .map_err(|e| format!("the configuration did not reload: {e}"))
        .and_then(|mut config| {
            let (spec, id) = okeanos::model::registry::resolve(&config, name);
            if spec.is_none() {
                return Err("no provider with an API key serves it".to_string());
            }
            // Pinned limits and capabilities in the config describe the configured model,
            // not the one picked here.
            let section = config.model.get_or_insert_with(Default::default);
            section.name = Some(name.to_string());
            section.tier = None;
            section.max_context = None;
            section.max_output = None;
            section.temperature = None;
            section.capabilities = None;
            section.edit_format = None;
            section.reasoning = None;
            if let Some(missing) = config.missing_required_model_capabilities(name).first() {
                let key = if *missing == "context size" {
                    "max_context"
                } else {
                    "tool_calling"
                };
                return Err(format!(
                    "capabilities of '{id}' are missing {missing}; declare it under [models.\"{name}\"] with {key} = ..."
                ));
            }
            let mut caps = config.to_model_capabilities(None);
            apply_learned_tier(&config, name, &mut caps);
            let mut params = caps.default_generation_params();
            if let Some((_, o)) = config.model_override(name)
                && let Some(t) = o.temperature
                && caps.temperature_supported
            {
                params.temperature = Some(t);
            }
            let model = build_active_model(&config, name, &caps);
            if model.is_mock() {
                return Err("no usable provider (is an API key set?)".to_string());
            }
            let cwd = loop_.project_root().cloned()
                .map(Ok).unwrap_or_else(std::env::current_dir)
                .map_err(|e| format!("failed to get session CWD: {e}"))?;
            let root = loop_
                .project_root()
                .map_or(cwd.as_path(), |path| path.as_path());
            let settings =
                interactive_model_settings(&config, caps, params, root, &cwd, &model_tools.todos)
                    .map_err(|e| format!("failed to rebuild model settings: {e:#}"))?;
            Ok((config, model, settings))
        });
    // Reloading rebuilds the tier, prompt, cap and tools for the new model while keeping the
    // history, so the previous model's tier never carries over.
    let previous_reasoning = loop_.reasoning_level().map(|level| level.to_string());
    let (level, message, offer) = match outcome {
        Ok((config, model, settings)) => {
            loop_.reload_provider_model(model, settings, &config, name, &mut model_tools.names);
            let mut reset = false;
            if let Some(previous) = previous_reasoning {
                if loop_.reasoning_levels().contains(&previous) {
                    let _ = loop_.set_reasoning(&previous).await;
                } else {
                    reset = true;
                }
            }
            if reset {
                tui_app
                    .emit_log(
                        LogLevel::Info,
                        "Thinking reset to default because the new model does not support the selected level."
                            .to_string(),
                    )
                    .await;
            }
            tui_app.set_current_model(name);
            if let Err(error) = Config::save_model_name(name) {
                tui_app
                    .emit_log(
                        LogLevel::Warn,
                        format!("Model switched, but could not save the selection: {error}"),
                    )
                    .await;
            }
            tui_app.set_reasoning_options(
                name,
                loop_.reasoning_levels(),
                loop_.reasoning_level().map(|level| level.to_string()),
            );
            tui_app.offer_reasoning_picker();
            let offer = tier_prompt_for(cli, loop_, name);
            (LogLevel::Info, format!("Now using {name}."), offer)
        }
        Err(e) => (
            LogLevel::Error,
            format!("Couldn't switch to {name}: {e}."),
            None,
        ),
    };
    tui_app.emit_log(level, message).await;
    offer
}

/// The `(model, tier)` to offer in the `/tier` picker, when the model needs one: its
/// classification is low-confidence (no benchmark rank), no tier is saved or learned, and
/// the user has not already dismissed the prompt for this model. Headless and RPC never ask.
#[cfg(feature = "tui")]
fn tier_prompt_for(
    cli: &Cli,
    loop_: &okeanos::harness::react::ReactLoop<ActiveModel>,
    name: &str,
) -> Option<(String, okeanos::model::ModelTier)> {
    if name.is_empty() || loop_.model().is_mock() || loop_.model().is_unavailable() {
        return None;
    }
    if !okeanos::model::classify_model(name).is_low_confidence() {
        return None;
    }
    if okeanos::model::profile::prompted_before(name)
        || okeanos::model::profile::load(name).is_some()
    {
        return None;
    }
    let config = Config::load_raw(cli.root.as_deref()).ok()?;
    if config.has_explicit_tier(name) {
        return None;
    }
    Some((name.to_string(), loop_.conversation().tier()))
}

/// Set the model tier for the current model (`None` = auto) and persist to global config.
#[cfg(feature = "tui")]
async fn set_model_tier(
    cli: &Cli,
    loop_: &mut okeanos::harness::react::ReactLoop<ActiveModel>,
    tui_app: &mut okeanos::ui::TerminalApp,
    model_tools: &mut InteractiveModelTools,
    tier: Option<okeanos::model::ModelTier>,
) -> Result<(), String> {
    use okeanos::events::LogLevel;

    let model_name = tui_app.get_current_model();
    if model_name.is_empty() {
        tui_app
            .emit_log(
                LogLevel::Warn,
                "No model selected. Use /model first.".to_string(),
            )
            .await;
        return Ok(());
    }

    if let Err(e) = Config::save_model_tier(&model_name, tier) {
        let msg = format!("Failed to save model tier: {e}");
        tui_app.emit_log(LogLevel::Error, msg.clone()).await;
        return Err(msg);
    }
    // Clear learned tier override so the user's explicit choice (or fresh auto detection) wins.
    okeanos::model::profile::reset(&model_name).ok();

    let reload = Config::load_raw(cli.root.as_deref())
        .map_err(|e| format!("the configuration did not reload: {e}"))
        .and_then(|mut config| {
            // If the user switched models via `/model`, compute capabilities for the active model
            // rather than the default configured model.
            let configured = config
                .model
                .as_ref()
                .and_then(|m| m.name.as_deref())
                .map(str::to_string);
            if configured.as_deref() != Some(model_name.as_str()) {
                let section = config.model.get_or_insert_with(Default::default);
                section.name = Some(model_name.clone());
                section.tier = None;
                section.max_context = None;
                section.max_output = None;
                section.temperature = None;
                section.capabilities = None;
            }
            let mut caps = config.to_model_capabilities(None);
            apply_learned_tier(&config, &model_name, &mut caps);
            let mut params = caps.default_generation_params();
            if let Some((_, o)) = config.model_override(&model_name)
                && let Some(t) = o.temperature
                && caps.temperature_supported
            {
                params.temperature = Some(t);
            }
            let model = build_active_model(&config, &model_name, &caps);
            if model.is_mock() {
                return Err("no usable provider (is an API key set?)".to_string());
            }
            let cwd = loop_
                .project_root()
                .cloned()
                .map(Ok)
                .unwrap_or_else(std::env::current_dir)
                .map_err(|e| format!("failed to get session CWD: {e}"))?;
            let root = loop_
                .project_root()
                .map_or(cwd.as_path(), |path| path.as_path());
            let settings =
                interactive_model_settings(&config, caps, params, root, &cwd, &model_tools.todos)
                    .map_err(|e| format!("failed to rebuild model settings: {e:#}"))?;
            loop_.reload_provider_model(
                model,
                settings,
                &config,
                &model_name,
                &mut model_tools.names,
            );
            Ok(())
        });

    match reload {
        Ok(()) => {
            tui_app.set_reasoning_options(
                &model_name,
                loop_.reasoning_levels(),
                loop_.reasoning_level().map(|level| level.to_string()),
            );
            let msg = match tier {
                Some(t) => format!("Model tier set to {t} for {model_name} (saved to config)."),
                None => format!("Model tier reset to auto for {model_name} (saved to config)."),
            };
            tui_app.emit_log(LogLevel::Info, msg).await;
            Ok(())
        }
        Err(e) => {
            let msg = format!("Saved tier, but could not reload session: {e}");
            tui_app.emit_log(LogLevel::Error, msg.clone()).await;
            Err(msg)
        }
    }
}
