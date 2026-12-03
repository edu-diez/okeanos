use crate::events::{Event, EventSender};
use crate::session::SessionManager;
use std::sync::Arc;
use tokio::sync::{Mutex, mpsc};

/// Configuration for headless/RPC mode.
#[derive(Debug, Clone)]
pub struct HeadlessConfig {
    /// Approval policy for privileged operations.
    pub approval_policy: ApprovalPolicy,
    /// Timeout for approval prompts (when policy is Prompt).
    pub approval_timeout_sec: u64,
    /// Whether to emit events as JSON to stdout (headless mode).
    pub json_output: bool,
    /// Whether to run in RPC mode (JSON-RPC over stdio).
    pub rpc_mode: bool,
}

/// Approval policy for headless mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalPolicy {
    /// Allow all privileged operations without prompting.
    Auto,
    /// Deny all privileged operations.
    Deny,
    /// Emit ApprovalRequest event and wait for Approval on stdin.
    Prompt,
}

impl Default for HeadlessConfig {
    fn default() -> Self {
        Self {
            approval_policy: ApprovalPolicy::Prompt,
            approval_timeout_sec: 30,
            json_output: true,
            rpc_mode: false,
        }
    }
}

/// Shared event emitter used by both TUI and headless modes.
/// This eliminates duplicate event logging logic.
#[derive(Clone)]
pub struct EventEmitter {
    event_tx: EventSender,
    session_manager: Option<Arc<Mutex<SessionManager>>>,
    json_output: bool,
    rpc_mode: bool,
}

impl EventEmitter {
    /// Create a new event emitter.
    pub fn new(event_tx: EventSender, json_output: bool, rpc_mode: bool) -> Self {
        Self {
            event_tx,
            session_manager: None,
            json_output,
            rpc_mode,
        }
    }

    /// Set the session manager for logging events to session log.
    pub fn with_session(mut self, session: Arc<Mutex<SessionManager>>) -> Self {
        self.session_manager = Some(session);
        self
    }

    /// Emit an event to the event stream.
    pub async fn emit(&self, event: Event) {
        let _ = self.event_tx.send(event.clone());

        // Log to session manager if available
        if let Some(session) = &self.session_manager {
            let mut session = session.lock().await;
            let _ = session.log_event(event.clone());
        }

        // Print JSON to stdout in headless mode
        if self.json_output
            && !self.rpc_mode
            && let Ok(json) = serde_json::to_string(&event)
        {
            println!("{json}");
        }
    }

    /// Print an event as JSON on stdout (headless mode) without broadcasting or logging it
    /// again; for events the loop already emitted.
    pub fn print_json(&self, event: &Event) {
        if self.json_output
            && !self.rpc_mode
            && let Ok(json) = serde_json::to_string(event)
        {
            println!("{json}");
        }
    }

    /// Emit a message event.
    pub async fn emit_message(&self, msg: crate::events::Message) {
        self.emit(Event::Message(msg)).await;
    }

    /// Emit a token delta event.
    pub async fn emit_token(&self, delta: String, ts: u64) {
        self.emit(Event::Token(crate::events::Token { delta, ts }))
            .await;
    }

    /// Emit a tool call event.
    pub async fn emit_tool_call(&self, call: crate::events::ToolCall) {
        self.emit(Event::ToolCall(call)).await;
    }

    /// Emit a tool result event.
    pub async fn emit_tool_result(&self, result: crate::events::ToolResult) {
        self.emit(Event::ToolResult(result)).await;
    }

    /// Emit an approval request event.
    pub async fn emit_approval_request(&self, req: crate::events::ApprovalRequest) {
        self.emit(Event::ApprovalRequest(req)).await;
    }

    /// Emit an approval decision event.
    pub async fn emit_approval(&self, approval: crate::events::Approval) {
        self.emit(Event::Approval(approval)).await;
    }

    /// Emit a todo event.
    pub async fn emit_todo(&self, todo: crate::events::Todo) {
        self.emit(Event::Todo(todo)).await;
    }

    /// Emit a status event.
    pub async fn emit_status(&self, status: crate::events::Status) {
        self.emit(Event::Status(status)).await;
    }

    /// Emit a snapshot progress event.
    pub async fn emit_snapshot_progress(&self, progress: crate::events::SnapshotProgress) {
        self.emit(Event::SnapshotProgress(progress)).await;
    }

    /// Emit a log event.
    pub async fn emit_log(&self, level: crate::events::LogLevel, message: String) {
        self.emit(Event::Log(crate::events::Log { level, message }))
            .await;
    }

    /// Emit an error event.
    pub async fn emit_error(&self, code: String, message: String) {
        self.emit(Event::Error(crate::events::ErrorEvent { code, message }))
            .await;
    }

    /// Emit a config modal event.
    pub async fn emit_config_modal(
        &self,
        action: crate::events::ConfigModalAction,
        step: Option<u8>,
        data: Option<serde_json::Value>,
    ) {
        self.emit(Event::ConfigModal(crate::events::ConfigModalEvent {
            action,
            step,
            data,
        }))
        .await;
    }

    /// Emit a config saved event.
    pub async fn emit_config_saved(
        &self,
        path: String,
        provider_kind: String,
        model: String,
        base_url: String,
    ) {
        self.emit(Event::ConfigSaved(crate::events::ConfigSaved {
            path,
            provider_kind,
            model,
            base_url,
        }))
        .await;
    }

    /// Emit an interrupted event.
    pub async fn emit_interrupted(&self, user_initiated: bool) {
        self.emit(Event::Interrupted(crate::events::Interrupted {
            user_initiated,
        }))
        .await;
    }
}

/// Answer the model's questions in headless mode according to the approval policy.
///
/// `auto` and `deny` have no user to ask, so every question resolves as `unavailable` and
/// the model proceeds on its best assumption. `prompt` prints the `Question` event as JSON
/// on stdout and reads the `Answer` as one JSON line on stdin; a missing, malformed or
/// late (after `approval_timeout_sec`) answer also resolves as `unavailable`.
pub async fn handle_headless_questions(
    mut question_rx: mpsc::Receiver<crate::events::Question>,
    answer_tx: mpsc::Sender<crate::events::Answer>,
    config: HeadlessConfig,
    event_emitter: EventEmitter,
) {
    use crate::events::{Answer, LogLevel};

    while let Some(question) = question_rx.recv().await {
        let answer = match config.approval_policy {
            ApprovalPolicy::Auto | ApprovalPolicy::Deny => {
                event_emitter
                    .emit_log(
                        LogLevel::Warn,
                        format!(
                            "No user to answer (--approval-policy {}): {}",
                            if config.approval_policy == ApprovalPolicy::Auto {
                                "auto"
                            } else {
                                "deny"
                            },
                            question.question
                        ),
                    )
                    .await;
                Answer::unavailable(question.id.clone())
            }
            ApprovalPolicy::Prompt => {
                event_emitter.print_json(&Event::Question(question.clone()));
                let line = read_stdin_line(config.approval_timeout_sec).await;
                match line.as_deref().map(str::trim).filter(|l| !l.is_empty()) {
                    Some(line) => match serde_json::from_str::<Answer>(line) {
                        Ok(a) if a.id == question.id => a,
                        _ => {
                            event_emitter
                                .emit_log(
                                    LogLevel::Error,
                                    "Invalid answer; the question is unavailable".to_string(),
                                )
                                .await;
                            Answer::unavailable(question.id.clone())
                        }
                    },
                    None => {
                        event_emitter
                            .emit_log(
                                LogLevel::Warn,
                                format!(
                                    "Answer timeout ({}s); the question is unavailable",
                                    config.approval_timeout_sec
                                ),
                            )
                            .await;
                        Answer::unavailable(question.id.clone())
                    }
                }
            }
        };
        if answer_tx.send(answer).await.is_err() {
            break;
        }
    }
}

/// One line from stdin, or `None` on timeout, end of input or a read error.
async fn read_stdin_line(timeout_sec: u64) -> Option<String> {
    use std::io::BufRead;
    tokio::time::timeout(
        std::time::Duration::from_secs(timeout_sec),
        tokio::task::spawn_blocking(|| {
            let mut line = String::new();
            std::io::BufReader::new(std::io::stdin())
                .read_line(&mut line)
                .ok()
                .filter(|n| *n > 0)
                .map(|_| line)
        }),
    )
    .await
    .ok()?
    .ok()?
}

/// What an RPC client sends to answer a question (`answer` method).
#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct AnswerParams {
    /// The question to answer; the oldest open one when absent.
    #[serde(default)]
    pub id: Option<String>,
    /// The typed answer (or an option's label).
    #[serde(default)]
    pub answer: Option<String>,
    /// 0-based index of the chosen option.
    #[serde(default)]
    pub option: Option<usize>,
    /// `answered` (default) or `cancelled` to dismiss the question.
    #[serde(default)]
    pub status: crate::events::AnswerStatus,
}

/// What an RPC client sends to steer the running turn (`steer` method).
#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct SteerParams {
    /// The message, delivered to the model as a user message at the next iteration boundary.
    #[serde(default)]
    pub message: String,
}

impl SteerParams {
    /// Hand the message to the running turn. The reply is `{"steered": true}` or
    /// `{"steered": false, "error": …}` (empty message, no turn running, inbox full); like
    /// `answer`, a refusal is a result, not a transport error.
    pub fn apply(&self, inbox: &crate::harness::SteerInbox) -> serde_json::Value {
        match inbox.send(&self.message) {
            Ok(()) => serde_json::json!({"steered": true}),
            Err(error) => serde_json::json!({"steered": false, "error": error.to_string()}),
        }
    }
}

/// Questions of an RPC session waiting for the client's `answer`. Cheap to clone.
#[derive(Clone, Default)]
pub struct PendingQuestions {
    open: Arc<Mutex<Vec<crate::events::Question>>>,
}

impl PendingQuestions {
    /// Follow the event stream: with the `prompt` policy a question stays open until the
    /// client answers it; `auto` and `deny` have no one to ask, so the question resolves as
    /// `unavailable` right away. Answers from any source close the entry. Subscribes before
    /// returning, so no question is missed.
    pub fn follow(
        event_tx: &EventSender,
        answer_tx: mpsc::Sender<crate::events::Answer>,
        policy: ApprovalPolicy,
    ) -> Self {
        use crate::events::Answer;
        let pending = Self::default();
        let open = pending.open.clone();
        let mut events = event_tx.subscribe();
        tokio::spawn(async move {
            loop {
                match events.recv().await {
                    Ok(Event::Question(q)) if policy == ApprovalPolicy::Prompt => {
                        open.lock().await.push(q);
                    }
                    Ok(Event::Question(q)) => {
                        let _ = answer_tx.send(Answer::unavailable(q.id)).await;
                    }
                    Ok(Event::Answer(a)) => open.lock().await.retain(|q| q.id != a.id),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(_) => break,
                    Ok(_) => {}
                }
            }
        });
        pending
    }

    /// Open questions, oldest first.
    pub async fn list(&self) -> Vec<crate::events::Question> {
        self.open.lock().await.clone()
    }

    /// Check a client's answer against its question and build the `Answer` to send.
    /// The question stays open when the answer is invalid, so the client can retry.
    pub async fn resolve(&self, params: AnswerParams) -> Result<crate::events::Answer, String> {
        use crate::events::{Answer, AnswerStatus};
        let open = self.open.lock().await;
        let question = match &params.id {
            Some(id) => open.iter().find(|q| &q.id == id),
            None => open.first(),
        }
        .ok_or_else(|| "no open question".to_string())?;

        let answer = match (params.status, params.option, params.answer) {
            (AnswerStatus::Cancelled, ..) => Answer::cancelled(question.id.clone()),
            (AnswerStatus::Unavailable, ..) => Answer::unavailable(question.id.clone()),
            (_, Some(i), _) => match question.options.get(i) {
                Some(option) => Answer::choice(question.id.clone(), i, option.label.clone()),
                None => return Err(format!("option {i} does not exist")),
            },
            (_, None, Some(text)) => Answer::text(question.id.clone(), text),
            (_, None, None) => return Err("give `answer` or `option`".to_string()),
        };
        crate::tool::ask::outcome(question, &answer)?;
        Ok(answer)
    }
}

/// Handle approval requests in headless mode based on policy.
pub async fn handle_headless_approvals(
    mut approval_rx: mpsc::Receiver<crate::events::ApprovalRequest>,
    approval_tx: mpsc::Sender<crate::events::Approval>,
    config: HeadlessConfig,
    event_emitter: EventEmitter,
) {
    use std::io::{BufRead, BufReader, stdin};
    use tokio::task;
    use tokio::time::{Duration, timeout};

    match config.approval_policy {
        ApprovalPolicy::Auto => {
            // Auto-approve all requests
            while let Some(req) = approval_rx.recv().await {
                let approval = crate::events::Approval {
                    id: req.id,
                    decision: crate::events::ApprovalDecision::Allow,
                };
                let _ = approval_tx.send(approval).await;
                event_emitter
                    .emit_log(
                        crate::events::LogLevel::Info,
                        format!("Auto-approved: {}", req.tool),
                    )
                    .await;
            }
        }
        ApprovalPolicy::Deny => {
            // Deny all requests
            while let Some(req) = approval_rx.recv().await {
                let approval = crate::events::Approval {
                    id: req.id,
                    decision: crate::events::ApprovalDecision::Deny,
                };
                let _ = approval_tx.send(approval).await;
                event_emitter
                    .emit_log(
                        crate::events::LogLevel::Warn,
                        format!("Auto-denied: {}", req.tool),
                    )
                    .await;
            }
        }
        ApprovalPolicy::Prompt => {
            // Emit approval request and wait for stdin JSON
            let mut line = String::new();

            loop {
                // Wait for an approval request
                let req = match approval_rx.recv().await {
                    Some(req) => req,
                    None => break, // Channel closed
                };

                // Emit the approval request event
                event_emitter.emit_approval_request(req.clone()).await;

                // Wait for approval decision on stdin with timeout
                line.clear();
                let read_result =
                    timeout(Duration::from_secs(config.approval_timeout_sec), async {
                        task::spawn_blocking(move || {
                            let mut reader = BufReader::new(stdin());
                            let mut line = String::new();
                            reader.read_line(&mut line).ok()?;
                            Some(line)
                        })
                        .await
                        .ok()
                        .flatten()
                    })
                    .await;

                let approval = match read_result {
                    Ok(Some(line)) if !line.trim().is_empty() => {
                        match serde_json::from_str::<crate::events::Approval>(&line) {
                            Ok(a) if a.id == req.id => a,
                            _ => {
                                event_emitter
                                    .emit_log(
                                        crate::events::LogLevel::Error,
                                        "Invalid approval decision; defaulting to deny".to_string(),
                                    )
                                    .await;
                                crate::events::Approval {
                                    id: req.id,
                                    decision: crate::events::ApprovalDecision::Deny,
                                }
                            }
                        }
                    }
                    Ok(Some(_)) | Ok(None) | Err(_) => {
                        event_emitter
                            .emit_log(
                                crate::events::LogLevel::Warn,
                                format!(
                                    "Approval timeout ({}s); defaulting to deny",
                                    config.approval_timeout_sec
                                ),
                            )
                            .await;
                        crate::events::Approval {
                            id: req.id,
                            decision: crate::events::ApprovalDecision::Deny,
                        }
                    }
                };

                let _ = approval_tx.send(approval).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{Answer, AnswerStatus, Question, QuestionOption, event_channel};

    fn which_db() -> Question {
        Question {
            id: "question-1".into(),
            question: "Which database?".into(),
            options: ["SQLite", "Postgres"]
                .map(|label| QuestionOption {
                    label: label.into(),
                    description: None,
                })
                .to_vec(),
            allow_free_text: false,
        }
    }

    async fn open_questions(pending: &PendingQuestions, n: usize) {
        for _ in 0..100 {
            if pending.list().await.len() == n {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("expected {n} open questions");
    }

    #[tokio::test]
    async fn auto_and_deny_policies_resolve_questions_as_unavailable() {
        for policy in [ApprovalPolicy::Auto, ApprovalPolicy::Deny] {
            let (event_tx, _keep) = event_channel();
            let (question_tx, question_rx) = mpsc::channel(4);
            let (answer_tx, mut answer_rx) = mpsc::channel(4);
            let config = HeadlessConfig {
                approval_policy: policy,
                json_output: false,
                ..Default::default()
            };
            tokio::spawn(handle_headless_questions(
                question_rx,
                answer_tx,
                config,
                EventEmitter::new(event_tx, false, false),
            ));

            question_tx.send(which_db()).await.unwrap();
            let answer = answer_rx.recv().await.unwrap();
            assert_eq!(answer, Answer::unavailable("question-1"), "{policy:?}");
        }
    }

    #[tokio::test]
    async fn rpc_questions_stay_open_until_the_client_answers() {
        let (event_tx, _keep) = event_channel();
        let (answer_tx, _answers) = mpsc::channel(4);
        let pending = PendingQuestions::follow(&event_tx, answer_tx, ApprovalPolicy::Prompt);
        assert_eq!(
            pending.resolve(AnswerParams::default()).await.unwrap_err(),
            "no open question"
        );

        event_tx.send(Event::Question(which_db())).unwrap();
        open_questions(&pending, 1).await;

        let by_label = AnswerParams {
            answer: Some("postgres".into()),
            ..Default::default()
        };
        assert_eq!(
            pending.resolve(by_label).await.unwrap(),
            Answer::text("question-1", "postgres")
        );
        let outside = AnswerParams {
            answer: Some("MySQL".into()),
            ..Default::default()
        };
        assert!(
            pending
                .resolve(outside)
                .await
                .unwrap_err()
                .contains("not one of the options")
        );
        let bad_index = AnswerParams {
            option: Some(5),
            ..Default::default()
        };
        assert!(pending.resolve(bad_index).await.is_err());
        assert_eq!(
            pending.list().await.len(),
            1,
            "invalid answers keep it open"
        );

        let chosen = AnswerParams {
            id: Some("question-1".into()),
            option: Some(1),
            ..Default::default()
        };
        assert_eq!(
            pending.resolve(chosen).await.unwrap(),
            Answer::choice("question-1", 1, "Postgres")
        );
        let dismissed = AnswerParams {
            status: AnswerStatus::Cancelled,
            ..Default::default()
        };
        assert_eq!(
            pending.resolve(dismissed).await.unwrap().status,
            AnswerStatus::Cancelled
        );

        // The loop's own `answer` event closes the entry.
        event_tx
            .send(Event::Answer(Answer::cancelled("question-1")))
            .unwrap();
        open_questions(&pending, 0).await;
    }

    #[test]
    fn the_steer_method_reports_acceptance_and_refusals_as_results() {
        let inbox = crate::harness::SteerInbox::default();
        let steer = |message: &str| SteerParams {
            message: message.into(),
        };
        let refused = steer("hello").apply(&inbox);
        assert_eq!(refused["steered"], false);
        assert!(refused["error"].as_str().unwrap().contains("no turn"));

        inbox.open_for_test();
        assert_eq!(steer("use sqlite").apply(&inbox)["steered"], true);
        let empty = steer("  ").apply(&inbox);
        assert_eq!(empty["steered"], false);
        assert!(empty["error"].as_str().unwrap().contains("empty"));
        assert_eq!(inbox.pending(), vec!["use sqlite".to_string()]);

        let parsed: SteerParams = serde_json::from_str(r#"{"message":"x"}"#).unwrap();
        assert_eq!(parsed.message, "x");
    }
    #[tokio::test]
    async fn rpc_without_a_user_policy_answers_unavailable_immediately() {
        let (event_tx, _keep) = event_channel();
        let (answer_tx, mut answer_rx) = mpsc::channel(4);
        let pending = PendingQuestions::follow(&event_tx, answer_tx, ApprovalPolicy::Auto);
        event_tx.send(Event::Question(which_db())).unwrap();
        assert_eq!(
            answer_rx.recv().await.unwrap(),
            Answer::unavailable("question-1")
        );
        assert!(pending.list().await.is_empty());
    }
}
