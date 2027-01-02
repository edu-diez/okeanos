use super::*;
use okeanos::events::{Event, LogLevel, Message, MessageRole};
use okeanos::harness::react::{LoopDecision, ReactError};
use okeanos::session::worktree::SessionWorktree;
use okeanos::ui::{TabAction, TerminalApp, tabs::TabDialog};
use std::path::{Path, PathBuf};
use tokio::sync::{broadcast, mpsc};

type AgentLoop = ReactLoop<ActiveModel>;
type TurnTask = tokio::task::JoinHandle<(AgentLoop, LoopDecision)>;
const MAX_SESSIONS: usize = 8;

struct Session {
    loop_: Option<AgentLoop>,
    task: Option<TurnTask>,
    app: Option<TerminalApp>,
    manager: Arc<tokio::sync::Mutex<SessionManager>>,
    log_rx: broadcast::Receiver<Event>,
    composer_rx: mpsc::Receiver<okeanos::ui::components::ComposerSubmission>,
    model_tools: InteractiveModelTools,
    worktree: Option<SessionWorktree>,
    workspace: Option<PathBuf>,
    title: String,
    unseen: bool,
    tier_due: Option<(String, okeanos::model::ModelTier)>,
    tier_open: Option<String>,
    provider_removal_pending: bool,
    #[cfg(feature = "mcp")]
    _mcp: Option<Arc<McpClient>>,
}

impl Session {
    fn new(
        app: &mut TerminalApp,
        loop_: AgentLoop,
        composer_rx: mpsc::Receiver<okeanos::ui::components::ComposerSubmission>,
        manager: Arc<tokio::sync::Mutex<SessionManager>>,
        model_tools: InteractiveModelTools,
    ) -> Self {
        let workspace = loop_
            .project_root()
            .map(|path| std::fs::canonicalize(path).unwrap_or_else(|_| path.clone()));
        Self {
            log_rx: app.event_sender().subscribe(),
            loop_: Some(loop_),
            task: None,
            app: None,
            manager,
            composer_rx,
            model_tools,
            worktree: None,
            workspace,
            title: "New session".into(),
            unseen: false,
            tier_due: None,
            tier_open: None,
            provider_removal_pending: false,
            #[cfg(feature = "mcp")]
            _mcp: None,
        }
    }

    fn start(
        &mut self,
        app: &mut TerminalApp,
        submission: okeanos::ui::components::ComposerSubmission,
    ) {
        let mut loop_ = self.loop_.take().expect("idle session owns its loop");
        let events = loop_.event_tx();
        let _ = events.send(Event::Message(Message {
            role: MessageRole::User,
            content: submission.text.clone(),
            tool_calls: None,
            tool_call_id: None,
            ts: current_timestamp(),
            thinking: None,
            extras: okeanos::model::MessageExtras {
                images: submission.images.clone(),
                ..Default::default()
            },
        }));
        if self.title == "New session" {
            self.title = submission
                .text
                .lines()
                .next()
                .unwrap_or("Session")
                .chars()
                .take(32)
                .collect();
        }
        let (cancel_tx, cancel_rx) = mpsc::channel(1);
        app.turn_shutdown_tx = Some(cancel_tx);
        app.set_turn_in_progress(true);
        self.task = Some(tokio::spawn(async move {
            let decision = match loop_
                .run_turn_with_images(submission.text, submission.images, cancel_rx)
                .await
            {
                Ok(decision) => decision,
                Err(ReactError::Interrupted) => {
                    let _ = events.send(Event::interrupted(true));
                    LoopDecision::Stop("Turn cancelled by user".into())
                }
                Err(error) => LoopDecision::Stop(error.to_string()),
            };
            (loop_, decision)
        }));
    }

    async fn poll(&mut self, app: &mut TerminalApp, selected: bool) -> anyhow::Result<()> {
        if self.task.as_ref().is_some_and(|task| task.is_finished()) {
            let (loop_, decision) = self
                .task
                .take()
                .expect("finished task")
                .await
                .context("session turn task failed")?;
            self.loop_ = Some(loop_);
            app.turn_shutdown_tx = None;
            app.set_pending_decision(decision);
            self.unseen = !selected;
        }
        self.apply_provider_removal(app).await;
        app.process_pending().await;
        if app.pending_decision().is_some() {
            app.on_turn_complete().await;
        }
        drain_log(&mut self.log_rx, &self.manager).await?;
        Ok(())
    }

    async fn provider_removed(&mut self, app: &mut TerminalApp, name: &str) {
        app.refresh_model_sources();
        if app
            .get_current_model()
            .split_once('/')
            .is_some_and(|(provider, _)| provider == name)
        {
            self.provider_removal_pending = true;
            if let Some(cancel) = &app.turn_shutdown_tx {
                let _ = cancel.try_send(());
            }
            self.apply_provider_removal(app).await;
        }
    }

    async fn apply_provider_removal(&mut self, app: &mut TerminalApp) {
        if self.provider_removal_pending
            && let Some(loop_) = &mut self.loop_
        {
            let caps = loop_.model_capabilities().clone();
            loop_.set_model(Arc::new(ActiveModel::Unavailable(caps)));
            self.provider_removal_pending = false;
            self.tier_due = None;
            self.tier_open = None;
            app.emit_log(LogLevel::Warn,
                "The active provider was removed. Select another model with /model or configure a provider with /provider.".into()).await;
        }
    }

    fn marker(&self, app: &TerminalApp) -> char {
        if app.approval_modal.is_visible() {
            '!'
        } else if app.input_composer.is_showing_question() {
            '?'
        } else if self.task.is_some() {
            '●'
        } else if self.unseen {
            '✓'
        } else {
            '○'
        }
    }
}

async fn drain_log(
    rx: &mut broadcast::Receiver<Event>,
    manager: &Arc<tokio::sync::Mutex<SessionManager>>,
) -> anyhow::Result<()> {
    let mut manager = manager.lock().await;
    loop {
        match rx.try_recv() {
            Ok(event) => {
                manager
                    .log_event(event)
                    .context("failed to append session event")?;
            }
            Err(broadcast::error::TryRecvError::Lagged(count)) => anyhow::bail!(
                "session event log lagged by {count} events; output cannot be silently lost"
            ),
            Err(_) => break,
        }
    }
    Ok(())
}

enum DialogPurpose {
    New { git: bool },
    Close { index: usize },
    Select,
    Restore { id: String },
    GitFetch,
}

fn offer_git_fetch_prompt(app: &mut TerminalApp) -> bool {
    if app.turn_in_progress
        || !app.input_composer.get_input().is_empty()
        || app.tab_dialog.is_some()
        || app.welcome_screen.is_visible()
        || app.config_modal.is_visible()
        || app.model_picker.is_visible()
        || app.reasoning_picker.is_visible()
        || app.tier_picker.is_visible()
        || app.sessions_picker.is_visible()
        || app.input_composer.is_showing_question()
        || app.approval_modal.is_visible()
        || app.command_palette.is_visible()
        || app.report_viewer.is_visible()
        || app.status_bar.is_popup_open()
    {
        return false;
    }
    app.tab_dialog = Some(TabDialog::new(
        "Keep branches current?",
        "This project is a git repository. Enable background `git fetch` so remote-tracking refs stay up to date while you work?".into(),
        &["Enable", "Don't enable", "Don't ask again"],
    ));
    true
}

fn save_git_fetch_choice(
    choice: usize,
    save: impl FnOnce(bool) -> Result<(), String>,
) -> Result<Option<bool>, String> {
    let enabled = match choice {
        0 => true,
        1 | 2 => false,
        _ => return Ok(None),
    };
    save(enabled)?;
    Ok(Some(enabled))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run(
    cli: &Cli,
    config: &Config,
    root: PathBuf,
    mut app: TerminalApp,
    loop_: AgentLoop,
    composer_rx: mpsc::Receiver<okeanos::ui::components::ComposerSubmission>,
    manager: Arc<tokio::sync::Mutex<SessionManager>>,
    (mut initial_prompt, startup_warning): (Option<String>, Option<String>),
    model_tools: InteractiveModelTools,
) -> anyhow::Result<()> {
    let source_cwd = root.clone();
    let mut sessions = vec![Session::new(
        &mut app,
        loop_,
        composer_rx,
        manager,
        model_tools,
    )];
    let mut active = 0;
    let mut dialog_purpose = None;
    let (shutdown_tx, mut shutdown_rx) = mpsc::channel(1);
    let signals = tokio::spawn(async move {
        #[cfg(unix)]
        {
            let mut term =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    .expect("SIGTERM handler");
            tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {} }
        }
        #[cfg(windows)]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
        let _ = shutdown_tx.send(()).await;
    });
    let had_startup_warning = startup_warning.is_some();
    if let Some(warning) = startup_warning {
        app.welcome_screen.hide();
        app.emit_log(LogLevel::Warn, warning).await;
        if app.provider_configured {
            app.open_model_picker().await;
        } else {
            app.open_config_modal();
        }
    }
    sessions[0].loop_.as_mut().unwrap().emit_status().await;
    if !had_startup_warning && app.provider_configured {
        sessions[0].tier_due = tier_prompt_for(
            cli,
            sessions[0].loop_.as_ref().unwrap(),
            &app.get_current_model(),
        );
    }
    // One-time prompt to enable background `git fetch` in git repositories.
    let mut git_prompt_pending = okeanos::git::should_prompt(&root, config.git.as_ref());
    let result = async {
        while app.running && shutdown_rx.try_recv().is_err() {
            // Every parked session keeps consuming events and draining its own log.
            for (index, session) in sessions.iter_mut().enumerate() {
                if index == active {
                    session.poll(&mut app, true).await?;
                } else {
                    let mut parked = session.app.take().expect("unfocused session view");
                    session.poll(&mut parked, false).await?;
                    if session.loop_.as_ref().is_some_and(|loop_| !loop_.model().is_unavailable())
                        && let Some(submission) = parked.take_next_queued()
                    {
                        session.start(&mut parked, submission);
                    }
                    session.app = Some(parked);
                }
            }
            let labels: Vec<_> = sessions.iter().enumerate().map(|(index, session)| {
                let view = if index == active { &app } else { session.app.as_ref().unwrap() };
                format!("{} {}", session.marker(view), session.title)
            }).collect();
            app.tab_labels = labels;
            app.selected_tab = active;
            let session = &mut sessions[active];
            pump_ui(&mut app, &mut session.log_rx, &session.manager).await?;
            for name in app.take_removed_providers() {
                for (index, session) in sessions.iter_mut().enumerate() {
                    if index == active {
                        session.provider_removed(&mut app, &name).await;
                    } else {
                        let mut parked = session.app.take().expect("unfocused session view");
                        session.provider_removed(&mut parked, &name).await;
                        session.app = Some(parked);
                    }
                }
            }

            if let Some(choice) = app.tab_dialog.as_mut().and_then(|dialog| dialog.result.take()) {
                app.tab_dialog = None;
                if let Some(choice) = choice {
                    match dialog_purpose.take() {
                        Some(DialogPurpose::New { git }) => {
                            let isolated = git && choice == 0;
                            match create_session(cli, config, &root, &source_cwd, &app, isolated, None).await {
                                Ok((mut session, new_app)) => {
                                    session.app = Some(new_app);
                                    sessions.push(session);
                                    let index = sessions.len() - 1;
                                    select(&mut sessions, &mut app, &mut active, index)?;
                                }
                                Err(error) => show_notice(&mut app, "Could not create tab", format!("{error:#}")),
                            }
                        }
                        Some(DialogPurpose::Close { index }) => {
                            if choice < 2 {
                                close_session(&mut sessions, &mut app, &mut active, index, choice == 1).await?;
                            }
                        }
                        Some(DialogPurpose::Select) => {
                            if choice < sessions.len() {
                                select(&mut sessions, &mut app, &mut active, choice)?;
                            }
                        }
                        Some(DialogPurpose::Restore { id }) if choice == 0 => {
                            match create_session(cli, config, &root, &source_cwd, &app, false, Some(&id)).await {
                                Ok((mut session, new_app)) => {
                                    session.app = Some(new_app);
                                    sessions.push(session);
                                    let index = sessions.len() - 1;
                                    select(&mut sessions, &mut app, &mut active, index)?;
                                }
                                Err(error) => show_notice(&mut app, "Could not restore session", format!("{error:#}")),
                            }
                        }
                        Some(DialogPurpose::Restore { .. }) => {}
                        Some(DialogPurpose::GitFetch) => {
                            match save_git_fetch_choice(choice, okeanos::config::Config::save_git_auto_fetch) {
                                Ok(Some(true)) => {
                                    okeanos::git::start_background_fetch(
                                        &root,
                                        &okeanos::config::GitSection {
                                            auto_fetch: Some(true),
                                            ..config.git.clone().unwrap_or_default()
                                        },
                                    );
                                }
                                Err(e) => {
                                    app.emit_log(
                                        okeanos::events::LogLevel::Error,
                                        format!("Failed to save git fetch preference: {e}"),
                                    ).await;
                                }
                                Ok(_) => {}
                            }
                        }
                        None => {}
                    }
                } else { dialog_purpose = None; }
            }
            if let Some(action) = app.tab_action.take() {
                match action {
                    TabAction::List => {
                        let labels: Vec<_> = app.tab_labels.iter().map(String::as_str).collect();
                        app.tab_dialog = Some(TabDialog::new("Live sessions",
                            "Select a session. Other sessions keep running.".into(), &labels));
                        dialog_purpose = Some(DialogPurpose::Select);
                    }
                    TabAction::Next | TabAction::Previous => {
                        let delta = if matches!(action, TabAction::Next) { 1 } else { sessions.len() - 1 };
                        let index = (active + delta) % sessions.len();
                        select(&mut sessions, &mut app, &mut active, index)?;
                    }
                    TabAction::Select(index) if index < sessions.len() =>
                        select(&mut sessions, &mut app, &mut active, index)?,
                    TabAction::New => {
                        if sessions.len() >= MAX_SESSIONS {
                            show_notice(&mut app, "Session limit", "The session limit (8) has been reached.".into());
                        } else {
                            let git = std::process::Command::new("git").args(["rev-parse", "--show-toplevel"])
                                .current_dir(&root).output().is_ok_and(|output| output.status.success());
                            let message = if git {
                                "Isolated: starts at HEAD; uncommitted and ignored files are NOT copied.\nShared: concurrent agents can overwrite each other's changes."
                            } else {
                                "This project is not in Git. Tabs will share files; concurrent agents can overwrite each other's changes."
                            };
                            app.tab_dialog = Some(TabDialog::new("New session", message.into(),
                                if git { &["Create isolated worktree", "Use shared checkout"] }
                                else { &["Confirm shared workspace"] }));
                            dialog_purpose = Some(DialogPurpose::New { git });
                        }
                    }
                    TabAction::Close(index) => {
                        if sessions.len() == 1 {
                            app.emit_log(LogLevel::Info, "Keep one tab open; Ctrl+Q exits all sessions.".into()).await;
                        } else if index < sessions.len() {
                            app.tab_dialog = Some(TabDialog::new("Close session",
                                "Closing interrupts this session. Keep preserves its worktree and history.\nCleanup removes only a clean worktree; dirty worktrees are retained.".into(),
                                &["Close and keep workspace", "Close and remove clean worktree", "Cancel"]));
                            dialog_purpose = Some(DialogPurpose::Close { index });
                        }
                    }
                    _ => {}
                }
            }
            let session = &mut sessions[active];
            if let Some(loop_) = &mut session.loop_ {
                if !app.tier_picker.is_visible()
                    && let Some(name) = session.tier_open.take()
                { let _ = okeanos::model::profile::mark_prompted(&name); }
                if let Some((name, suggested)) = session.tier_due.take() {
                    if app.offer_tier_picker(suggested) { session.tier_open = Some(name); }
                    else { session.tier_due = Some((name, suggested)); }
                }
                if app.take_provider_reload() {
                    reload_provider(cli, loop_, &mut app, &mut session.model_tools).await;
                }
                if let Some(name) = app.take_model_switch() {
                    session.tier_due = switch_model(cli, loop_, &mut app, &mut session.model_tools, &name).await;
                }
                if let Some(level) = app.take_reasoning_selection()
                    && let Err(error) = loop_.set_reasoning(&level).await
                { app.emit_log(LogLevel::Error, error).await; }
                if let Some(tier) = app.take_tier_selection() {
                    let _ = set_model_tier(cli, loop_, &mut app, &mut session.model_tools, tier).await;
                }
                if let Ok(action) = app.undo_redo_rx.try_recv() {
                    let result = match action {
                        okeanos::ui::UndoRedoAction::Undo => loop_.undo(),
                        okeanos::ui::UndoRedoAction::Redo => loop_.redo(),
                    };
                    if let Err(error) = result {
                        app.emit_log(LogLevel::Error, format!("Snapshot action failed: {error}")).await;
                    }
                }
                if app.compaction_rx.try_recv().is_ok() {
                    match loop_.compact_context().await {
                        Ok(_) => app.emit_log(LogLevel::Info, "Compaction finished.".into()).await,
                        Err(error) => app.emit_log(LogLevel::Error, error.to_string()).await,
                    }
                }
                if let Some(id) = app.take_session_restore() {
                    if sessions.len() >= MAX_SESSIONS {
                        show_notice(&mut app, "Session limit", "The session limit (8) has been reached.".into());
                        continue;
                    }
                    app.tab_dialog = Some(TabDialog::new(
                        "Restore session",
                        "The restored session uses its saved workspace. If another tab uses it, concurrent edits can conflict.".into(),
                        &["Restore in saved workspace", "Cancel"],
                    ));
                    dialog_purpose = Some(DialogPurpose::Restore { id });
                    continue;
                }
                let submission = initial_prompt.take().map(okeanos::ui::components::ComposerSubmission::text)
                    .or_else(|| session.composer_rx.try_recv().ok())
                    .or_else(|| app.take_next_queued());
                if let Some(submission) = submission {
                    if loop_.model().is_unavailable() || (loop_.model().is_mock() && std::env::var_os("OKEANOS_REPLAY_SESSION").is_none()) {
                        app.input_composer.set_input_with_images(&submission.text, submission.images);
                        if app.provider_configured { app.open_model_picker().await; } else { app.open_config_modal(); }
                    } else { session.start(&mut app, submission); }
                }
            }
            // One-time prompt to enable background `git fetch`.
            if git_prompt_pending && offer_git_fetch_prompt(&mut app) {
                dialog_purpose = Some(DialogPurpose::GitFetch);
                git_prompt_pending = false;
            }
            tokio::time::sleep(FRAME).await;
        }
        Ok::<(), anyhow::Error>(())
    }.await;
    signals.abort();
    let cleanup = shutdown(&mut sessions, &mut app, active).await;
    let terminal = app.cleanup();
    result.and(cleanup).and(terminal)
}

fn select(
    sessions: &mut [Session],
    app: &mut TerminalApp,
    active: &mut usize,
    index: usize,
) -> anyhow::Result<()> {
    if index == *active {
        return Ok(());
    }
    let mut next = sessions[index].app.take().expect("parked tab");
    let result = next.swap_terminal(app);
    std::mem::swap(&mut next, app);
    sessions[*active].app = Some(next);
    sessions[index].unseen = false;
    *active = index;
    result.context("failed to redraw selected tab")
}

fn show_notice(app: &mut TerminalApp, title: &str, message: String) {
    app.tab_dialog = Some(TabDialog::new(title, message, &["OK"]));
}

async fn shutdown(
    sessions: &mut [Session],
    app: &mut TerminalApp,
    active: usize,
) -> anyhow::Result<()> {
    let mut session_info: Vec<(String, String)> = Vec::new();
    for session in sessions.iter() {
        let id = session
            .manager
            .lock()
            .await
            .current_session_id()
            .unwrap_or("unknown")
            .to_string();
        session_info.push((id, session.title.clone()));
    }

    let mut errors = Vec::new();
    for (index, session) in sessions.iter_mut().enumerate() {
        let view = if index == active {
            &mut *app
        } else {
            session.app.as_mut().unwrap()
        };
        if let Some(cancel) = &view.turn_shutdown_tx {
            let _ = cancel.try_send(());
        }
    }
    for (index, session) in sessions.iter_mut().enumerate() {
        if let Some(mut task) = session.task.take() {
            match tokio::time::timeout(std::time::Duration::from_secs(5), &mut task).await {
                Ok(Ok((loop_, _))) => session.loop_ = Some(loop_),
                _ => {
                    task.abort();
                    let _ = task.await;
                }
            }
        }
        let view = if index == active {
            &mut *app
        } else {
            session.app.as_mut().unwrap()
        };
        view.process_pending().await;
        if let Err(error) = drain_log(&mut session.log_rx, &session.manager).await {
            errors.push(format!("session {}: {error:#}", index + 1));
        }
        if let Err(error) = session.manager.lock().await.end_session() {
            errors.push(format!("session {}: failed to flush: {error:#}", index + 1));
        }
    }

    // Print session IDs and titles so the user can resume later.
    if !session_info.is_empty() {
        eprintln!();
        eprintln!("Session(s):");
        for (id, title) in &session_info {
            eprintln!("  {id}  {title}");
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        anyhow::bail!("{}", errors.join("; "))
    }
}

async fn close_session(
    sessions: &mut Vec<Session>,
    app: &mut TerminalApp,
    active: &mut usize,
    index: usize,
    cleanup: bool,
) -> anyhow::Result<()> {
    let mut stopped_cleanly = true;
    if let Some(cancel) = &app.turn_shutdown_tx {
        let _ = cancel.try_send(());
    }
    if let Some(mut task) = sessions[index].task.take() {
        match tokio::time::timeout(std::time::Duration::from_secs(5), &mut task).await {
            Ok(Ok((loop_, _))) => sessions[index].loop_ = Some(loop_),
            _ => {
                task.abort();
                let _ = task.await;
                stopped_cleanly = false;
            }
        }
    }
    app.process_pending().await;
    let session = &mut sessions[index];
    drain_log(&mut session.log_rx, &session.manager).await?;
    sessions[index].manager.lock().await.end_session()?;
    let warning = if cleanup {
        if let Some(worktree) = sessions[index].worktree.clone() {
            let path = std::fs::canonicalize(worktree.path())
                .unwrap_or_else(|_| worktree.path().to_path_buf());
            if !stopped_cleanly {
                Some(format!(
                    "Turn did not stop cleanly; workspace retained at {}.",
                    path.display()
                ))
            } else if sessions.iter().enumerate().any(|(other, session)| {
                other != index && session.workspace.as_deref() == Some(path.as_path())
            }) {
                Some(format!(
                    "Another tab uses this workspace; retained at {}.",
                    path.display()
                ))
            } else {
                match tokio::task::spawn_blocking(move || worktree.cleanup()).await {
                    Ok(result) => result.err().map(|error| error.to_string()),
                    Err(error) => Some(format!(
                        "Could not finish workspace cleanup at {}: {error}",
                        path.display()
                    )),
                }
            }
        } else {
            None
        }
    } else {
        None
    };
    let next = if index == 0 { 1 } else { index - 1 };
    select(sessions, app, active, next)?;
    sessions.remove(index);
    if *active > index {
        *active -= 1;
    }
    if let Some(warning) = warning {
        show_notice(app, "Workspace retained", warning);
    }
    Ok(())
}

async fn create_session(
    cli: &Cli,
    config: &Config,
    root: &Path,
    source: &Path,
    previous: &TerminalApp,
    isolated: bool,
    resume: Option<&str>,
) -> anyhow::Result<(Session, TerminalApp)> {
    let worktree = if isolated {
        let id = uuid::Uuid::new_v4().to_string();
        let storage = okeanos::session::session_storage_root(root).join("worktrees");
        let root = root.to_path_buf();
        Some(
            tokio::task::spawn_blocking(move || {
                SessionWorktree::create(&root, &storage, &id, true)
            })
            .await
            .context("worktree creation task failed")??,
        )
    } else {
        None
    };
    let worktree_path = worktree.as_ref().map(|tree| tree.path().to_path_buf());
    create_session_in_workspace(cli, config, root, source, previous, worktree, resume)
        .await
        .with_context(|| match worktree_path {
            Some(path) => format!(
                "tab initialization failed; the worktree was retained at {}",
                path.display()
            ),
            None => "tab initialization failed".into(),
        })
}

#[allow(clippy::too_many_arguments)]
async fn create_session_in_workspace(
    cli: &Cli,
    config: &Config,
    root: &Path,
    source: &Path,
    previous: &TerminalApp,
    worktree: Option<SessionWorktree>,
    resume: Option<&str>,
) -> anyhow::Result<(Session, TerminalApp)> {
    let mut manager = SessionManager::new_with_config(root, config.rotation.clone())?;
    let resumed_cwd =
        if let Some(id) = resume {
            let (header, _, _) = manager.load_session(id)?;
            Some(std::fs::canonicalize(header.cwd).context(
                "saved session workspace is missing; restore its worktree before resuming",
            )?)
        } else {
            None
        };
    let cwd = resumed_cwd
        .as_deref()
        .unwrap_or_else(|| worktree.as_ref().map_or(source, |worktree| worktree.path()));
    let (events, warnings) = if let Some(id) = resume {
        let resumed = manager.resume_session(id, cwd, root)?;
        (resumed.events, resumed.warnings)
    } else {
        manager.start_session(cwd, root)?;
        (Vec::new(), Vec::new())
    };
    let session_id = manager.current_session_id().unwrap().to_string();
    let snapshots = cwd.join(".git").exists()
        || cli.snapshots
        || config
            .snapshots
            .as_ref()
            .and_then(|section| section.enabled)
            .unwrap_or(false);
    let manager = Arc::new(tokio::sync::Mutex::new(manager));
    let mut app = TerminalApp::new_session(
        previous.current_theme().variant,
        Some(manager.clone()),
        snapshots,
        #[cfg(feature = "markdown")]
        config
            .ui
            .as_ref()
            .and_then(|ui| ui.markdown_render.as_deref())
            .and_then(|mode| mode.parse().ok())
            .unwrap_or_default(),
    )?;
    app.welcome_screen.hide();
    app.inherit_session_preferences(previous);
    app.conversation.set_show_thinking(
        config
            .ui
            .as_ref()
            .and_then(|ui| ui.show_thinking.as_deref())
            .and_then(|mode| mode.parse().ok())
            .unwrap_or_default(),
    );
    app.set_config_status(
        previous.provider_configured,
        Some(previous.get_current_model()),
    );
    app.set_current_model(&previous.get_current_model());
    let worktrees = okeanos::session::session_storage_root(root).join("worktrees");
    let project_name = workspace_project_name(cwd, root, &worktrees);
    app.set_workspace(cwd.to_path_buf(), project_name);
    let (messages, todos) = replay_events(&events);
    let mut selected_config = Config::load_raw(cli.root.as_deref())?;
    let name = previous.get_current_model();
    let section = selected_config.model.get_or_insert_with(Default::default);
    if section.name.as_deref() != Some(&name) {
        section.tier = None;
        section.max_context = None;
        section.max_output = None;
        section.temperature = None;
        section.capabilities = None;
        section.reasoning = None;
    }
    section.name = Some(name.clone());
    if previous.provider_configured {
        let missing = selected_config.missing_required_model_capabilities(&name);
        anyhow::ensure!(
            missing.is_empty(),
            "model '{name}' is missing {}",
            missing.join(" and ")
        );
    }
    let mut caps = selected_config.to_model_capabilities(None);
    apply_learned_tier(&selected_config, &name, &mut caps);
    let mut params = caps.default_generation_params();
    if let Some(reasoning) = previous.current_reasoning()
        && caps.reasoning_levels.iter().any(|level| level == reasoning)
    {
        params.reasoning = Some(okeanos::model::ReasoningLevel::new(reasoning));
    }
    if let Some((_, override_)) = selected_config.model_override(&name)
        && let Some(temperature) = override_.temperature
        && caps.temperature_supported
    {
        params.temperature = Some(temperature);
    }
    if let Some(temperature) = cli.temperature
        && caps.temperature_supported
    {
        params.temperature = Some(temperature as f64);
    }
    if let Some(max_tokens) = cli.max_tokens
        && max_tokens > 0
        && max_tokens <= caps.max_output
    {
        params.max_tokens = Some(max_tokens);
    }
    let scope = workspace_scope(config, cwd)?;
    let mut settings = interactive_model_settings(
        &selected_config,
        caps.clone(),
        params.clone(),
        cwd,
        cwd,
        &todos,
    )?;
    settings.tools.rebind_workspace_scope(scope.clone());
    #[cfg(feature = "mcp")]
    let _mcp = init_mcp_client(&mut settings.tools, config).await?;
    #[cfg(feature = "mcp")]
    let mcp_summary = match &_mcp {
        Some(client) => Some(client.summary().await),
        None => None,
    };
    #[cfg(not(feature = "mcp"))]
    let mcp_summary = None;
    let registry = Arc::new(config.load_agent_registry(Arc::new(settings.tools.clone()))?);
    let policy = build_policy(
        config,
        cli,
        config
            .permissions
            .as_ref()
            .and_then(|p| p.allow_list.clone())
            .unwrap_or_else(|| vec!["todo".into()]),
    );
    app.set_permission_mode(policy.mode_handle());
    let model_tools = InteractiveModelTools {
        todos,
        names: settings.tools.names(),
    };
    let mut loop_ = ReactLoop::new(
        build_active_model(&selected_config, &name, &caps),
        settings.conversation,
        settings.tools,
        ReactConfig {
            max_iterations: config.context.as_ref().and_then(|c| c.max_iterations),
            max_elapsed_sec: config.context.as_ref().and_then(|c| c.max_elapsed_sec),
            generation_params: params,
            fallback: config.react_fallback_config(),
            ..Default::default()
        },
        app.event_sender(),
    )
    .with_policy(policy)
    .with_hooks(build_hooks(config, cwd))
    .with_approval_receiver(app.take_approval_receiver().unwrap())
    .with_answer_receiver(app.take_answer_receiver().unwrap())
    .with_steering(app.steer_inbox())
    .with_project_root(cwd.to_path_buf())
    .with_workspace_scope(scope)
    .with_compaction(okeanos::context::CompactionConfig::from_section(
        config.compaction.as_ref(),
    ))
    .with_verify(config.verify.as_ref())
    .with_checks(&config.checks)
    .with_model_overrides(config, &name)
    .with_agent_registry(registry)
    .with_mcp_summary(mcp_summary)
    .with_cost_tracker(build_cost_tracker(&selected_config, &name, &caps));
    if snapshots {
        loop_ = loop_.with_snapshot_store(SnapshotStore::for_session(cwd, &session_id)?);
    }
    let omitted = loop_.restore_history(messages);
    app.set_reasoning_options(
        &name,
        loop_.reasoning_levels(),
        loop_.reasoning_level().map(|level| level.to_string()),
    );
    if let Some(model) = build_summarizer(config) {
        loop_ = loop_.with_summarizer_model(model);
    }
    let snapshot = Arc::new(std::sync::RwLock::new(loop_.context_breakdown()));
    loop_ = loop_.with_context_snapshot(snapshot.clone());
    app.set_context_snapshot(snapshot);
    app.show_restored_session(
        &events,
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
    let composer = app.take_composer_receiver().unwrap();
    let mut session = Session::new(&mut app, loop_, composer, manager, model_tools);
    session.worktree = worktree;
    #[cfg(feature = "mcp")]
    {
        session._mcp = _mcp;
    }
    session.loop_.as_mut().unwrap().emit_status().await;
    for warning in warnings {
        app.emit_log(LogLevel::Warn, format!("Session load: {warning}"))
            .await;
    }
    if omitted > 0 {
        app.emit_log(
            LogLevel::Warn,
            format!(
                "{omitted} messages did not fit the context window; use /compact or a larger model."
            ),
        )
        .await;
    }
    Ok((session, app))
}

pub(super) fn workspace_scope(
    config: &Config,
    cwd: &Path,
) -> anyhow::Result<Arc<okeanos::tool::workspace::WorkspaceScope>> {
    let perms = config.permissions.as_ref();
    okeanos::tool::workspace::WorkspaceScope::new(
        cwd,
        perms
            .and_then(|p| p.extra_write_roots.as_ref())
            .into_iter()
            .flatten()
            .map(|root| PathBuf::from(shellexpand::tilde(root).as_ref())),
        okeanos::tool::sandbox::SandboxPolicy {
            mode: perms
                .and_then(|p| p.sandbox.as_deref())
                .and_then(|mode| mode.parse().ok())
                .unwrap_or_default(),
            network: perms.and_then(|p| p.sandbox_network).unwrap_or(false),
            roots: Vec::new(),
        },
        perms.and_then(|p| p.protect_secrets).unwrap_or(true),
        perms.and_then(|p| p.env_allowlist.clone()),
    )
    .map_err(anyhow::Error::msg)
}

fn workspace_project_name(cwd: &Path, root: &Path, worktrees: &Path) -> Option<String> {
    let cwd = std::fs::canonicalize(cwd).ok()?;
    let worktrees = std::fs::canonicalize(worktrees).ok()?;
    if !cwd.starts_with(worktrees) {
        return None;
    }
    root.file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use okeanos::model::MockModel;
    use okeanos::model::mock::MockResponse;
    use okeanos::tool::{Tool, ToolError, ToolExecutionResult, ToolSpec};
    use tokio::sync::{Notify, Semaphore};

    #[test]
    fn managed_workspaces_use_project_name_without_changing_shared_workspace_labels() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        let worktrees = temp.path().join("worktrees");
        let workspace = worktrees.join("session-id");
        let shared = temp.path().join("other");
        for path in [&root, &workspace, &shared] {
            std::fs::create_dir_all(path).unwrap();
        }
        assert_eq!(
            workspace_project_name(&workspace, &root, &worktrees).as_deref(),
            Some("project")
        );
        assert_eq!(workspace_project_name(&shared, &root, &worktrees), None);
    }

    struct Gate {
        started: Arc<Notify>,
        release: Arc<Semaphore>,
    }

    #[async_trait::async_trait]
    impl Tool for Gate {
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
        fn spec(&self) -> ToolSpec {
            ToolSpec::new(
                "gate",
                "Wait for test release",
                serde_json::json!({"type":"object"}),
            )
        }
        async fn execute(&self, _: serde_json::Value) -> Result<ToolExecutionResult, ToolError> {
            self.started.notify_one();
            self.release.acquire().await.unwrap().forget();
            Ok(ToolExecutionResult::output("released"))
        }
    }

    fn fixture(root: &Path, name: &str, gate: Option<Gate>) -> (Session, TerminalApp) {
        let mut manager = SessionManager::with_storage_root(root.join(name), None).unwrap();
        manager.start_session(root, root).unwrap();
        let manager = Arc::new(tokio::sync::Mutex::new(manager));
        let mut app = TerminalApp::new_session(
            okeanos::ui::ThemeVariant::Dark,
            Some(manager.clone()),
            false,
            #[cfg(feature = "markdown")]
            okeanos::ui::components::RenderMode::Auto,
        )
        .unwrap();
        app.welcome_screen.hide();
        let model = MockModel::frontier(name);
        if gate.is_some() {
            model.push_response(MockResponse {
                content: String::new(),
                tool_calls: Some(vec![okeanos::events::ToolCall {
                    id: "gate-1".into(),
                    name: "gate".into(),
                    args: serde_json::json!({}),
                    status: okeanos::events::ToolCallStatus::Pending,
                }]),
                thinking: None,
                usage: None,
                should_error: None,
                truncated: false,
            });
        }
        model.push_response(MockResponse {
            content: format!("{name} finished"),
            tool_calls: None,
            thinking: None,
            usage: None,
            should_error: None,
            truncated: false,
        });
        let caps = model.capabilities().clone();
        let todos = TodoList::new();
        let mut tools = okeanos::tool::ToolRegistry::new();
        if let Some(gate) = gate {
            tools.register(gate);
        }
        let loop_ = ReactLoop::new(
            Arc::new(ActiveModel::Mock(model)),
            Conversation::with_system_prompt("Test".into(), caps.max_context, caps),
            tools,
            ReactConfig::default(),
            app.event_sender(),
        )
        .with_policy(okeanos::harness::Policy::new(vec!["gate".into()]));
        let composer = app.take_composer_receiver().unwrap();
        let session = Session::new(
            &mut app,
            loop_,
            composer,
            manager,
            InteractiveModelTools {
                todos,
                names: Vec::new(),
            },
        );
        (session, app)
    }

    #[test]
    fn git_fetch_prompt_waits_for_dialogs_turns_and_drafts() {
        let root = tempfile::tempdir().unwrap();
        let (_, mut app) = fixture(root.path(), "fetch", None);
        app.welcome_screen.show();
        assert!(!offer_git_fetch_prompt(&mut app));
        app.welcome_screen.hide();
        app.config_modal.show();
        assert!(!offer_git_fetch_prompt(&mut app));
        app.config_modal.hide();
        app.set_turn_in_progress(true);
        assert!(!offer_git_fetch_prompt(&mut app));
        app.set_turn_in_progress(false);
        app.input_composer.set_input("An unsent prompt");
        assert!(!offer_git_fetch_prompt(&mut app));
        assert_eq!(app.input_composer.get_input(), "An unsent prompt");
        app.input_composer.set_input("");
        app.input_composer.show_question(okeanos::events::Question {
            id: "question".into(),
            question: "Choose a port".into(),
            options: Vec::new(),
            allow_free_text: true,
        });
        assert!(!offer_git_fetch_prompt(&mut app));
        app.input_composer.hide_question();
        app.tab_dialog = Some(TabDialog::new("Existing dialog", String::new(), &["OK"]));
        assert!(!offer_git_fetch_prompt(&mut app));
        assert_eq!(app.tab_dialog.as_ref().unwrap().title, "Existing dialog");
        app.tab_dialog = None;
        app.fleet_view
            .add_subagent("child".into(), "explore".into(), 1);
        app.report_viewer
            .show(app.fleet_view.agent("child").unwrap().clone());
        assert!(!offer_git_fetch_prompt(&mut app));
        app.report_viewer.hide();
        assert!(offer_git_fetch_prompt(&mut app));
        assert!(app.tab_dialog.is_some());
    }

    #[test]
    fn git_fetch_answers_persist_and_suppress_next_launch() {
        let root = tempfile::tempdir().unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "--quiet"])
                .current_dir(root.path())
                .status()
                .unwrap()
                .success()
        );
        let path = root.path().join("global.toml");
        for (choice, enabled) in [(0, true), (1, false), (2, false)] {
            std::fs::write(&path, "[git]\nrefresh_secs = 600\n[context]\ncap = 8192\n").unwrap();
            let config = Config::load_from_raw(Some(&path), None).unwrap();
            assert!(okeanos::git::should_prompt(
                root.path(),
                config.git.as_ref()
            ));
            let result = save_git_fetch_choice(choice, |enabled| {
                Config::save_git_auto_fetch_at(&path, enabled)
            })
            .unwrap();
            assert_eq!(result, Some(enabled));
            let reloaded = Config::load_from_raw(Some(&path), None).unwrap();
            let git = reloaded.git.as_ref().unwrap();
            assert_eq!(git.auto_fetch, Some(enabled));
            assert!(!okeanos::git::should_prompt(root.path(), Some(git)));
            assert_eq!(git.refresh_secs, Some(600));
            assert_eq!(reloaded.context.as_ref().unwrap().cap, Some(8192));
        }
    }

    #[test]
    fn git_fetch_answer_reports_persistence_failure_without_overwriting_config() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("global.toml");
        let broken = "invalid = [";
        std::fs::write(&path, broken).unwrap();
        let result =
            save_git_fetch_choice(2, |enabled| Config::save_git_auto_fetch_at(&path, enabled));
        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), broken);
    }

    #[tokio::test]
    async fn removing_provider_disables_matching_tabs_without_losing_history() {
        let root = tempfile::tempdir().unwrap();
        let (mut session, mut app) = fixture(root.path(), "idle", None);
        app.set_current_model("removed/model");
        app.set_model_sources(Arc::new(Vec::new));
        session
            .loop_
            .as_mut()
            .unwrap()
            .restore_history(vec![Message {
                role: MessageRole::User,
                content: "keep history".into(),
                tool_calls: None,
                tool_call_id: None,
                ts: 0,
                thinking: None,
                extras: Default::default(),
            }]);
        session.provider_removed(&mut app, "other").await;
        assert!(!session.loop_.as_ref().unwrap().model().is_unavailable());
        session.provider_removed(&mut app, "removed").await;
        session.poll(&mut app, true).await.unwrap();
        let loop_ = session.loop_.as_ref().unwrap();
        assert!(loop_.model().is_unavailable());
        assert_eq!(loop_.conversation().messages()[0].content, "keep history");
        assert!(!app.provider_configured);
    }

    #[tokio::test]
    async fn removing_provider_cancels_running_turn_before_reusing_its_model() {
        let root = tempfile::tempdir().unwrap();
        let started = Arc::new(Notify::new());
        let (mut session, mut app) = fixture(
            root.path(),
            "busy",
            Some(Gate {
                started: started.clone(),
                release: Arc::new(Semaphore::new(0)),
            }),
        );
        app.set_current_model("removed/model");
        app.set_model_sources(Arc::new(Vec::new));
        session.start(
            &mut app,
            okeanos::ui::components::ComposerSubmission::text("wait"),
        );
        started.notified().await;
        session.provider_removed(&mut app, "removed").await;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while session.loop_.is_none() {
                session.poll(&mut app, true).await.unwrap();
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(session.loop_.as_ref().unwrap().model().is_unavailable());
        assert!(!session.provider_removal_pending);
    }

    #[tokio::test]
    async fn switching_tabs_preserves_drafts_and_background_turns_keep_running() {
        let root = tempfile::tempdir().unwrap();
        let started = Arc::new(Notify::new());
        let release = Arc::new(Semaphore::new(0));
        let (mut one, mut app) = fixture(
            root.path(),
            "one",
            Some(Gate {
                started: started.clone(),
                release: release.clone(),
            }),
        );
        one.start(
            &mut app,
            okeanos::ui::components::ComposerSubmission::text("first task"),
        );
        tokio::time::timeout(std::time::Duration::from_secs(3), started.notified())
            .await
            .unwrap();
        app.input_composer.set_input("draft one");
        let (mut two, mut second_app) = fixture(root.path(), "two", None);
        second_app.input_composer.set_input("draft two");
        two.app = Some(second_app);
        let mut sessions = vec![one, two];
        let mut active = 0;
        select(&mut sessions, &mut app, &mut active, 1).unwrap();
        assert_eq!(app.input_composer.get_input(), "draft two");
        assert!(!sessions[0].task.as_ref().unwrap().is_finished());
        sessions[1].start(
            &mut app,
            okeanos::ui::components::ComposerSubmission::text("second task"),
        );
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while !sessions[1].task.as_ref().unwrap().is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        sessions[1].poll(&mut app, true).await.unwrap();
        assert!(!app.is_turn_in_progress());
        assert!(!sessions[0].task.as_ref().unwrap().is_finished());
        release.add_permits(1);
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while !sessions[0].task.as_ref().unwrap().is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let mut parked = sessions[0].app.take().unwrap();
        sessions[0].poll(&mut parked, false).await.unwrap();
        assert!(sessions[0].unseen);
        sessions[0].app = Some(parked);
        select(&mut sessions, &mut app, &mut active, 0).unwrap();
        assert_eq!(app.input_composer.get_input(), "draft one");
        assert!(!sessions[0].unseen);
        shutdown(&mut sessions, &mut app, active).await.unwrap();
        for (index, session) in sessions.iter().enumerate() {
            let manager = session.manager.lock().await;
            let saved = manager.list_sessions().unwrap();
            let (_, events, _) = manager.load_session(&saved[0].id).unwrap();
            let contents: Vec<_> = events
                .iter()
                .filter_map(|event| match event {
                    Event::Message(message) => Some(message.content.as_str()),
                    _ => None,
                })
                .collect();
            assert!(contents.contains(&if index == 0 {
                "one finished"
            } else {
                "two finished"
            }));
            assert!(!contents.contains(&if index == 0 {
                "two finished"
            } else {
                "one finished"
            }));
        }
    }

    #[tokio::test]
    async fn background_question_keeps_its_own_answer_route() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use okeanos::events::{Answer, Question, QuestionOption};

        let root = tempfile::tempdir().unwrap();
        let (mut one, mut app) = fixture(root.path(), "one", None);
        let (mut two, second_app) = fixture(root.path(), "two", None);
        app.input_composer.set_input("unsent draft");
        app.event_tx
            .send(Event::Question(Question {
                id: "q-one".into(),
                question: "Continue?".into(),
                options: vec![QuestionOption {
                    label: "Yes".into(),
                    description: None,
                }],
                allow_free_text: true,
            }))
            .unwrap();
        one.poll(&mut app, true).await.unwrap();
        two.app = Some(second_app);
        let mut sessions = vec![one, two];
        let mut active = 0;
        select(&mut sessions, &mut app, &mut active, 1).unwrap();

        // After swap, take the answer receivers from the current apps
        let mut answer_one = sessions[0]
            .app
            .as_mut()
            .unwrap()
            .take_answer_receiver()
            .unwrap();
        let mut answer_two = app.take_answer_receiver().unwrap();

        assert!(!app.input_composer.is_showing_question());
        assert!(
            sessions[0]
                .app
                .as_ref()
                .unwrap()
                .input_composer
                .is_showing_question()
        );
        app.event_tx
            .send(Event::Question(Question {
                id: "q-two".into(),
                question: "Which option?".into(),
                options: vec![
                    QuestionOption {
                        label: "First".into(),
                        description: None,
                    },
                    QuestionOption {
                        label: "Second".into(),
                        description: None,
                    },
                ],
                allow_free_text: false,
            }))
            .unwrap();
        app.process_pending().await;
        for code in [KeyCode::Down, KeyCode::Enter] {
            app.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
                .await
                .unwrap();
        }
        assert_eq!(
            answer_two.try_recv().unwrap(),
            Answer::choice("q-two", 1, "Second")
        );
        assert!(answer_one.try_recv().is_err());
        select(&mut sessions, &mut app, &mut active, 0).unwrap();
        assert!(app.input_composer.is_showing_question());
        for code in [KeyCode::End, KeyCode::Enter, KeyCode::Char('é')] {
            app.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
                .await
                .unwrap();
        }
        app.handle_paste(" one\ntwo");
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .unwrap();
        assert_eq!(
            answer_one.try_recv().unwrap(),
            Answer::text("q-one", "é one two")
        );
        assert_eq!(app.input_composer.get_input(), "unsent draft");
    }

    #[tokio::test]
    async fn shutdown_interrupts_background_turns_and_flushes_every_log() {
        let root = tempfile::tempdir().unwrap();
        let started = Arc::new(Notify::new());
        let (mut one, mut app) = fixture(
            root.path(),
            "one",
            Some(Gate {
                started: started.clone(),
                release: Arc::new(Semaphore::new(0)),
            }),
        );
        one.start(
            &mut app,
            okeanos::ui::components::ComposerSubmission::text("blocked task"),
        );
        tokio::time::timeout(std::time::Duration::from_secs(3), started.notified())
            .await
            .unwrap();
        let (mut two, other) = fixture(root.path(), "two", None);
        two.app = Some(other);
        let mut sessions = vec![one, two];
        let mut active = 0;
        select(&mut sessions, &mut app, &mut active, 1).unwrap();
        tokio::time::timeout(
            std::time::Duration::from_secs(7),
            shutdown(&mut sessions, &mut app, active),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(sessions.iter().all(|session| session.task.is_none()));
        let manager = sessions[0].manager.lock().await;
        let saved = manager.list_sessions().unwrap();
        let (_, events, _) = manager.load_session(&saved[0].id).unwrap();
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::Message(message)
            if message.content == "blocked task"))
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::Interrupted(_)))
        );
    }

    #[tokio::test]
    async fn closing_tab_preserves_worktree_used_by_another_tab() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init"]);
        git(&["config", "user.name", "test"]);
        git(&["config", "user.email", "test@example.invalid"]);
        std::fs::write(repo.join("tracked"), "content").unwrap();
        git(&["add", "tracked"]);
        git(&["commit", "-m", "initial"]);
        let worktree =
            SessionWorktree::create(&repo, &temp.path().join("worktrees"), "test", false).unwrap();
        let path = std::fs::canonicalize(worktree.path()).unwrap();
        let (mut one, mut app) = fixture(temp.path(), "one", None);
        one.worktree = Some(worktree);
        one.workspace = Some(path.clone());
        let (mut two, other) = fixture(temp.path(), "two", None);
        two.workspace = Some(path.clone());
        two.app = Some(other);
        let mut sessions = vec![one, two];
        let mut active = 0;
        close_session(&mut sessions, &mut app, &mut active, 0, true)
            .await
            .unwrap();
        assert!(path.exists());
        assert!(
            app.tab_dialog
                .as_ref()
                .unwrap()
                .message
                .contains("Another tab")
        );
    }

    #[tokio::test]
    async fn shutdown_flushes_other_sessions_after_one_log_lags() {
        let root = tempfile::tempdir().unwrap();
        let (one, mut app) = fixture(root.path(), "one", None);
        for _ in 0..4100 {
            app.event_tx
                .send(Event::Log(okeanos::events::Log {
                    level: LogLevel::Info,
                    message: "overflow".into(),
                }))
                .unwrap();
        }
        let (mut two, other) = fixture(root.path(), "two", None);
        other
            .event_tx
            .send(Event::Log(okeanos::events::Log {
                level: LogLevel::Info,
                message: "preserved".into(),
            }))
            .unwrap();
        two.app = Some(other);
        let mut sessions = vec![one, two];
        assert!(shutdown(&mut sessions, &mut app, 0).await.is_err());
        let manager = sessions[1].manager.lock().await;
        assert!(manager.current_session_id().is_none());
        let saved = manager.list_sessions().unwrap();
        let (_, events, _) = manager.load_session(&saved[0].id).unwrap();
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::Log(log) if log.message == "preserved"))
        );
    }
}
