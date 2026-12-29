//! Golden frames for the main screen, the sidebar and the overlays (tui-design.md §9).
//!
//! Each scene renders through `TerminalApp::render_ui` at 80×24 and 120×40 in both themes.
//! The text must match `src/ui/golden/{scene}_{w}x{h}.txt` in either theme; run with
//! `OKEANOS_UPDATE_GOLDEN=1` to rewrite the files after an intended change.

use super::components::test_util::{assert_golden, buffer_text};
use super::components::{
    AgentReportViewer, ApprovalModal, CommandPalette, ConfigModal, ConversationPane, FleetView,
    Header, InputComposer, LogTailPanel, ModelPicker, QuestionCard, ReasoningPicker,
    SessionsPicker, StatusBar, TierPicker, TodoPanel, WelcomeScreen,
};
use super::layout::LayoutRects;
use super::project::ProjectInfo;
use super::{TerminalApp, Theme};
use crate::events::{
    ApprovalRequest, ContextUsage, Event, Log, LogLevel, Message, MessageRole, Question,
    QuestionOption, Status, Todo, ToolCall, ToolCallStatus, ToolResult,
};
use crate::model::ModelTier;
use crate::tool::diff::{FileChange, Snapshot};
use ratatui::style::Color;
use ratatui::{Terminal, backend::TestBackend, layout::Rect};
use std::sync::Arc;

const SIZES: [(u16, u16); 2] = [(80, 24), (120, 40)];

#[derive(Clone, Copy, PartialEq)]
enum Overlay {
    None,
    Approval,
    Palette,
    Question,
    Welcome,
    AgentReport,
}

struct Scene {
    header: Header,
    conversation: ConversationPane,
    todos: TodoPanel,
    fleet: FleetView,
    logs: LogTailPanel,
    status: StatusBar,
    composer: InputComposer,
    approval: ApprovalModal,
    question: QuestionCard,
    palette: CommandPalette,
    welcome: WelcomeScreen,
    report_viewer: AgentReportViewer,
    theme: Arc<Theme>,
}

fn message(role: MessageRole, content: &str) -> Event {
    Event::Message(Message {
        role,
        content: content.to_string(),
        tool_calls: None,
        tool_call_id: None,
        ts: 0,
        thinking: None,
        extras: Default::default(),
    })
}

impl Scene {
    fn new(theme: Arc<Theme>, overlay: Overlay) -> Self {
        let mut header = Header::new(theme.clone());
        header.set_connected(true);
        let mut composer = InputComposer::new(theme.clone());
        composer.set_project(ProjectInfo {
            name: "okeanos".into(),
            branch: Some("main".into()),
        });
        let mut scene = Self {
            header,
            conversation: ConversationPane::new(theme.clone()),
            todos: TodoPanel::new(theme.clone()),
            fleet: FleetView::new(theme.clone()),
            logs: LogTailPanel::new(theme.clone()),
            status: StatusBar::new(theme.clone()),
            composer,
            approval: ApprovalModal::new(theme.clone()),
            question: QuestionCard::new(theme.clone()),
            palette: CommandPalette::new(theme.clone(), true),
            welcome: WelcomeScreen::new(theme.clone(), "0.0.0".into()),
            report_viewer: AgentReportViewer::new(theme.clone()),
            theme,
        };
        scene.conversation.set_reduced_motion(true);
        scene.status.update(Status {
            model: "demo-model".into(),
            tier: Some(ModelTier::Mid),
            tier_source: None,
            reasoning: None,
            provider_configured: true,
            tokens_in: 1_200,
            cache_read_tokens: 0,
            tokens_out: 340,
            context: Some(ContextUsage {
                used_tokens: 18_400,
                cap_tokens: 128_000,
            }),
            cost_usd: 0.0123,
            elapsed_ms: 0,
            retries: 0,
            mode: "default".into(),
            mcp: None,
        });
        scene.fill();
        if overlay != Overlay::Welcome {
            scene.welcome.hide();
        }
        match overlay {
            Overlay::None | Overlay::Welcome => {}
            Overlay::Approval => scene.approval.show(approval_request()),
            Overlay::Palette => scene.palette.show(),
            Overlay::Question => scene.question.show(question()),
            Overlay::AgentReport => {
                scene
                    .fleet
                    .add_subagent("explore-1".into(), "explore".into(), 1);
                scene.fleet.handle_event(&Event::SubAgentComplete(crate::events::SubAgentComplete {
                    subagent_id: "explore-1".into(),
                    todo_id: "todo-1".into(),
                    summary: "Completed exploration".into(),
                    tokens_used: 1200,
                    result: ToolResult {
                        id: "report-1".into(), name: "subagent".into(), args: serde_json::json!({}),
                        output: "## Findings\n\nThe session log is an append-only JSONL file.\n\n\
                            - Every completed message is persisted.\n- Resume restores the conversation.\n\n\
                            ```rust\nsession.append(&event)?;\n```\n\nThe parent receives this report separately.".into(),
                        ok: true, duration_ms: 1, truncated: false, exit_code: Some(0),
                        timed_out: false, cancelled: false, images: Vec::new(),
                    },
                    ts: 0,
                }));
                scene
                    .report_viewer
                    .show(scene.fleet.agent("explore-1").unwrap().clone());
            }
        }
        scene
    }

    /// A short transcript, three todos and a few log lines.
    fn fill(&mut self) {
        let events = [
            message(MessageRole::User, "Where is the session log written?"),
            message(MessageRole::Assistant, "Let me check the session module."),
            Event::ToolCall(ToolCall {
                id: "call-1".into(),
                name: "read".into(),
                args: serde_json::json!({"path": "src/session.rs"}),
                status: ToolCallStatus::Pending,
            }),
            Event::ToolResult(ToolResult {
                id: "call-1".into(),
                name: "read".into(),
                args: serde_json::json!({"path": "src/session.rs"}),
                output: "pub fn append(...)".into(),
                ok: true,
                duration_ms: 12,
                truncated: false,
                exit_code: None,
                timed_out: false,
                cancelled: false,
                images: Vec::new(),
            }),
            message(
                MessageRole::Assistant,
                "## Session log\n\nEach event is appended as one JSONL line:\n\n\
                 - `Message` and `ToolCall` events\n- todo and plan state\n\n\
                 ```rust\nsession.append(&event)?;\n```",
            ),
        ];
        for event in &events {
            self.conversation.handle_event(event);
        }
        for (id, title, done) in [
            ("1", "Read the session module", true),
            ("2", "Explain the JSONL format", false),
            ("3", "Check --resume", false),
        ] {
            self.todos.handle_event(&Event::Todo(Todo {
                id: id.into(),
                title: title.into(),
                done,
            }));
        }
        for (level, text, time) in [
            (LogLevel::Info, "session started", "09:41:00"),
            (LogLevel::Debug, "loaded AGENTS.md", "09:41:01"),
            (
                LogLevel::Warn,
                "pricing unknown; cost shown as $0",
                "09:41:02",
            ),
        ] {
            let log = Log {
                level,
                message: text.into(),
            };
            self.logs.add_log_at(log, time.into());
        }
    }

    fn render(&mut self, width: u16, height: u16, sidebar: bool) -> ratatui::buffer::Buffer {
        let area = Rect::new(0, 0, width, height);
        let layout = LayoutRects::with_sidebar(area, &self.theme, sidebar);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                TerminalApp::render_ui(
                    frame,
                    &layout,
                    &mut self.header,
                    &mut self.conversation,
                    &mut self.todos,
                    &mut self.fleet,
                    &mut self.status,
                    &mut self.logs,
                    &self.approval,
                    &self.question,
                    &self.palette,
                    &mut self.composer,
                    &self.welcome,
                    &ConfigModal::new(self.theme.clone()),
                    &ModelPicker::new(self.theme.clone()),
                    &ReasoningPicker::new(self.theme.clone()),
                    &TierPicker::new(self.theme.clone()),
                    &SessionsPicker::new(self.theme.clone()),
                    &mut self.report_viewer,
                    &self.theme,
                    None,
                );
            })
            .unwrap();
        terminal.backend().buffer().clone()
    }
}

fn approval_request() -> ApprovalRequest {
    let before = "fn main() {\n    println!(\"hello\");\n}\n";
    let after = "fn main() {\n    println!(\"hello, okeanos\");\n    run();\n}\n";
    ApprovalRequest {
        id: "a1".into(),
        tool: "edit".into(),
        args: serde_json::json!({"path": "src/main.rs"}),
        diff: Some(
            FileChange::new(
                "src/main.rs",
                Snapshot::Text(before.into()),
                Snapshot::Text(after.into()),
            )
            .to_diff(),
        ),
    }
}

fn question() -> Question {
    Question {
        id: "q1".into(),
        question: "Which database should the service use?".into(),
        options: [
            ("SQLite", "embedded, zero setup"),
            ("Postgres", "hosted, concurrent writers"),
        ]
        .into_iter()
        .map(|(label, description)| QuestionOption {
            label: label.into(),
            description: Some(description.into()),
        })
        .collect(),
        allow_free_text: true,
    }
}

/// Text drawn in its own background color would be invisible.
fn assert_no_invisible_text(buf: &ratatui::buffer::Buffer, name: &str) {
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            let cell = &buf[(x, y)];
            let visible = !cell.symbol().trim().is_empty();
            if visible && cell.fg != Color::Reset && cell.fg == cell.bg {
                panic!("{name}: '{}' at ({x},{y}) has fg == bg", cell.symbol());
            }
        }
    }
}

/// Render `overlay` over the transcript in both themes at both sizes.
fn check(scene: &str, overlay: Overlay, sidebar: bool) {
    for (width, height) in SIZES {
        let name = format!("{scene}_{width}x{height}");
        let mut frames = Vec::new();
        for theme in [Theme::default_dark(), Theme::default_light()] {
            let buf = Scene::new(theme, overlay).render(width, height, sidebar);
            assert_no_invisible_text(&buf, &name);
            frames.push(buffer_text(&buf));
        }
        assert_eq!(frames[0], frames[1], "{name}: dark and light text differ");
        assert_golden(&name, &frames[0]);
    }
}

#[test]
fn golden_main_screen() {
    check("main", Overlay::None, false);
}

#[test]
fn golden_sidebar_open() {
    check("sidebar", Overlay::None, true);
}

#[test]
fn golden_approval_with_diff() {
    check("approval", Overlay::Approval, false);
}

#[test]
fn golden_command_palette() {
    check("palette", Overlay::Palette, false);
}

#[test]
fn golden_question_card() {
    check("question", Overlay::Question, false);
}

#[test]
fn golden_welcome() {
    check("welcome", Overlay::Welcome, false);
}

#[test]
fn golden_agent_report() {
    check("agent_report", Overlay::AgentReport, false);
}
