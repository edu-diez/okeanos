# Architecture

How okeanos is structured: subsystems, data flow, boundaries and dependency rules. The tree below is a guide to the main modules rather than an exhaustive listing. Requirements live in [design/product-spec.md](design/product-spec.md) and the visual spec in [design/tui-design.md](design/tui-design.md).

## Major subsystems

| Subsystem | Responsibility | Key traits/interfaces |
|-----------|----------------|-----------------------|
| **CLI entry** (`src/main.rs`, `src/commands/`, `src/modes/`, `src/wiring.rs`) | Argument parsing (clap), mode selection (interactive/headless/RPC), binary startup/shutdown, signal handling (tokio `signal`), graceful shutdown orchestration. | `Cli` (clap derive), `Mode` enum, `ShutdownHandler` |
| **Config** (`src/config/`) | Global user config (`$XDG_CONFIG_HOME/okeanos/config.toml`, falling back to `~/.config/okeanos/`, resolved through the home directory on Windows) + project-local config walk-up, TOML parsing, env var / file secret substitution, defaults, validation. | `Config`, `ConfigLayer`, `SecretRef` |
| **ReAct loop** (`src/harness/react/`) | Core control flow: think → call tool → observe → repeat; context-cap enforcement; bounded retries; error-in-context. | `Harness`, `ReactLoop`, `LoopDecision` |
| **Stop-time checks** (`src/harness/react/checks.rs`, `src/harness/checks.rs`) | M49. Trusted-project `[[checks]]` run once when the loop stops after successful file changes; file globs select relevant checks. Execution uses the ordinary `run` tool authorization and process boundary; bounded failures join `Stop` hook feedback for at most 3 continuation rounds. | `CheckSection`, `ReactLoop::with_checks` |
| **Model abstraction** (`src/model/`) | Provider-agnostic chat completions + streaming; capability negotiation; OpenAI-compatible/OpenRouter at launch; mock provider for tests. | `Model` trait, `ModelCapabilities`, `OpenAICompatible` provider, `MockModel` |
| **Tool system** (`src/tool/`) | JSON-schema function calling; text-based tool calling for models without native FC; tool registry; execution with permission checks; lenient parse + validate-before-execute; edit format (diff/patch + whole-file fallback); interruptible tool execution. `read` can return a line-based source/Markdown outline before file contents (M48). `web_fetch` provides bounded, policy-checked HTTP(S) retrieval to mid/frontier tiers (M50). | `Tool` trait, `ToolSpec` (JSON schema), `ToolRegistry`, `TextToolParser`, `EditFormat`, `ToolExecutor` |
| **Permission layer** (`src/perm/`) | Safe-by-default boundary: allow-list, confirm-before-write/delete/network, argument-aware `run` rules and command-scoped session grants (M29). Optional OS sandbox for `run` (M30, see below). | `Policy`, `Permission`, `ApprovalDecision` |
| **Tool execution** (`src/tool/execute/`) | Interruptible local process execution; default timeout; merged ordered output with bounded head/tail capture; process-tree kill (Unix process group / Windows Job Object); exit-based completion with bounded drain; scrubbed environment; closed stdin; no controlling terminal (Unix: new session); head/tail output truncation counted vs cap. Currently implemented in `src/tool/builtin/run.rs`. Incremental output (M31): `Tool::execute_streaming(args, ToolOutputSink)` (default delegates to `execute`); the ReAct loop forwards sink chunks as ephemeral `ToolOutput` events (not session-logged, capped per call). | `ToolExecutor`, `ProcessHandle`, `StreamBuffer` |
| **Workspace confinement** (`src/tool/workspace.rs`) | M29's process-wide roots remain for legacy entry points. ACP sessions instead own an immutable `WorkspaceScope` containing a canonical base, validated writable roots, secret-read setting, sandbox policy, environment allowlist and background-job manager; scoped tools resolve relative paths against that base and never consult another session's roots. Canonicalization rejects symlink/`..` escapes and protects `.git` and `.env*`. | `WorkspaceScope`, `set_roots`, `guard_write` |
| **File IO** (`src/tool/builtin/fsio.rs`) | `write`/`edit` write atomically (temp file + fsync + rename, symlinks written through), run blocking IO off the async executor, preserve BOM/uniform CRLF, refuse non-UTF-8 files and files over 20 MiB, and reject modifying a file that changed since the model last `read` it (content-hash stamp). | `atomic_write`, `check_unchanged` |
| **Provider HTTP** (`src/model/http.rs`) | A client builder per `ProviderSpec` with a 30 s connect timeout and a 120 s per-read idle timeout (`OKEANOS_HTTP_CONNECT_TIMEOUT_SECS` / `OKEANOS_HTTP_READ_TIMEOUT_SECS`); optional `socks5_proxy` uses SOCKS5 only for that provider's chat, streaming and model-list calls. Client build failures never fall back to direct traffic; a stalled stream surfaces as a retryable `StreamInterrupted`. Web fetch, MCP, OTLP and catalog/discovery use separate direct clients. | `provider_client` |
| **Background jobs** (`src/tool/builtin/jobs.rs`) | M32. `run` with `background: true` spawns through the same guard/sandbox/env-scrubbing path and returns a job id; a supervisor task per job keeps a bounded output tail. `job_output` (Read) polls new output/status, `job_kill` (Process, approval-gated) stops the tree. Max 8 running jobs; jobs die with the runtime. Mid/Frontier tiers only. | `JobManager`, `JobOutputTool`, `JobKillTool` |
| **Questions** (`src/tool/ask.rs`, `src/harness/react/ask.rs`) | M42. The read-only `ask` tool (mid/frontier tiers, registered by `tool::builtin_registry`) declares its schema in `tool/ask.rs`; `ReactLoop` intercepts the call (like `agent`/`exit_plan`), validates it, emits a `Question` event and waits on its answer receiver (`with_answer_receiver`) until the matching `Answer` arrives or the turn is interrupted (then `cancelled`). No receiver means `unavailable`. No timeout in the loop: headless `prompt` applies `--approval-timeout-sec` itself. Sub-agent questions carry the `<subagent_id>/` id prefix and the parent's answer router (`ensure_answer_router`, same design as the approval router) delivers the answer to the right child. | `AskTool`, `Question`, `Answer`, `AnswerRoutes` |
| **Steering** (`src/harness/steering.rs`, `src/harness/react/steer.rs`) | M45. Messages the user sends to a running turn. `SteerInbox` is a small shared, bounded (5) inbox that accepts messages only while a turn runs (`ReactLoop` opens it at turn start and closes it at the end); the TUI composer and the RPC `steer` method are its senders. `ReactLoop::with_steering` makes the top-level loop read it in `prepare_iteration`, between iterations only, so a message is never inserted between a tool call and its result. Each message goes through the prompt hooks and `@file` expansion, is added with `Conversation::add_steering_message` (counts against the cap, one compaction tried) and announced as a session-logged `message` event with `extras.steered`. Sub-agents get no inbox. | `SteerInbox`, `SteerError`, `SteerParams` |
| **OS sandbox** (`src/tool/sandbox.rs`) | Optional (M30), independent of approvals. `permissions.sandbox = none \| read-only \| workspace-write` (default `none`), `permissions.sandbox_network` (default `false`). `Sandbox` trait rewrites the `run` command line to spawn through an external helper — Linux: `bwrap`; macOS: `sandbox-exec` (Seatbelt); Windows: unsupported, so an enabled sandbox fails closed. ACP supplies a captured per-session `SandboxPolicy`; other modes retain the process-installed default. Nothing is linked (no C deps; musl-safe). | `Sandbox`, `SandboxMode`, `SandboxPolicy`, `set_policy` |
| **Edit format** (`src/tool/edit/`) | Diff/patch default for frontier; whole-file/str_replace fallback for small models; per-model edit-format hint; preflight-validate patches before applying; never silently truncate or partially apply. | `EditFormat`, `PatchValidator`, `PatchApplier` |
| **Cost budget** (`src/cost/`) | `CostTracker` is always created (`wiring::build_cost_tracker`) so the status bar shows an estimate with no configuration; it prices provider-reported usage once per model call. Limits are opt-in: hard session cost cap (USD) and per-turn soft warning threshold; cache-aware input pricing from the model catalog or user per-model config; missing cache rates fall back to plain input pricing with a warning; an unpriced model logs one warning and estimates $0. | `CostBudget`, `CostTracker` |
| **Conversation & context** (`src/context/`) | Message history, tiered system prompt + `skills/` concatenation, hard context cap, context-cap error, approximate token counting, cost estimation, selective file inclusion, history-turn capping per tier, context window warnings before cap, and M46's live next-request breakdown (`/context`, RPC `context`) from the assembled prompt, history and tool specs. | `Conversation`, `ContextCap`, `TokenCounter`, `ContextBreakdown`, `CostEstimate`, `Tier`, `SelectiveContext`, `ContextWarnings` |
| **Durable memory** (`src/context/memory.rs`, `src/tool/builtin/remember.rs`) | Cross-session context (M28): hierarchical `AGENTS.md`/`CLAUDE.md` instruction loading (user dir → project root → CWD), size-capped with explicit truncation notices; file-based memory store (`MEMORY.md` index + topic files, project and user scope) with the index injected into the system prompt; `remember` tool writes through the permission layer. All loading happens once at startup, synchronously, from a handful of small files; no embeddings, no index service. | `MemoryConfig`, `InstructionFile`, `MemoryIndex`, `ProjectContext`, `RememberTool` |
| **Session resume** (`src/session/`) | Append-only JSONL log, session header (id, cwd, version), resume by session ID, per-project session directory under the user data dir or `OKEANOS_SESSIONS_DIR` (`session_storage_root`; the project-local `.okeanos/sessions` is read for older sessions only), corrupted-line tolerance. | `SessionLog`, `SessionHeader`, `ResumeStore` |
| **Session log** (`src/session/`) | Append-only JSONL log of messages, tool calls, results, approvals, snapshot events; session header with id/cwd/version; resume by session ID; storage per project in the user data dir, never in the repository. | `SessionLog`, `SessionHeader`, `ResumeStore` |
| **Git snapshots** (`src/snapshot/`) | Git snapshots (via the `git` CLI) before destructive actions and on `/undo`/`/redo` boundaries; auto-enabled when the project root contains a `.git` directory; configurable via `[snapshots] enabled` or `--snapshots` CLI flag; snapshot store. | `SnapshotStore`, `UndoRedo` |
| **Sub-agent delegation** (`src/harness/subagent.rs`, `src/tool/agent.rs`) | Dedicated `agent` / `wait_agent` / `exit_plan` tools (schemas in `src/tool/agent.rs`, handled by `ReactLoop`); `todo.delegate` kept as a background-spawn alias. Built-in `explore`/`plan`/`general` profiles (overridable via user/project profiles). Per-sub-agent ReAct loop with isolated context, tool subset, real model resolution, turn/token limits, depth limit; concurrency cap (4); approval routing by `<subagent_id>/` id prefix; worktree cleanup (changed `branch` worktrees are committed to `okeanos/<id>` first); foreground results returned as the tool result, background results delivered as `<subagent-result>` user messages and awaited before a turn completes; child spend charged to the parent's `CostTracker`. | `SubAgent`, `AgentProfile`, `AgentRegistry`, `SubAgentHandle`, `SubAgentProgress`, `SubAgentComplete`, `WorkspaceHandle` |
| **TUI** (`src/ui/`) | Terminal rendering per tui-design.md; ratatui + crossterm; themes from `assets/themes/`. M58 owns a bounded set of interactive sessions; each owns its ReAct loop, session log, event stream, approval/answer/steering routes and immutable workspace scope. Per-session views and channels retain composer and rendering state; tab switching changes focus only. Additional Git tabs use persistent worktrees; user changes are never auto-committed or discarded. | `TerminalApp`, `Theme`, components (conversation, modal, status bar, FleetView, …) |
| **Headless/RPC** (`src/headless.rs`) | JSON event emitter shared with TUI; stdio or JSON-RPC transport; identical event stream to TUI (tui-design.md §7). | `HeadlessDriver`, `JsonRpcServer` (feature-gated) |
| **Logging** | `tracing` spans/events; JSON subscriber via tracing-subscriber; `RUST_LOG` filtering. | — |

## Ownership boundaries

- **Harness owns:** ReAct loop state, context cap, retry policy, dispatch to tools/models, approval gating. It is the single source of truth for task progress.
- **Model owns:** Provider-specific request/response shaping, auth headers, SSE stream parsing, capability negotiation, text-based tool output parsing. The harness never touches provider internals directly.
- **Model capabilities own:** Declared per-model capabilities (tool_calling, structured_output, thinking, max_context, max_output, temperature_supported). Explicit TOML override for local/self-hosted models; fail closed on missing required capability.
- **Text tool parsing owns:** Parsing raw model output into tool invocations for models without native function calling; lenient repair of common quote/bracket errors.
- **Selective context owns:** Choosing which files to include based on task relevance (symbol scanning via ripgrep, pure Rust); capping history turns per model tier.
- **Edit format owns:** Diff/patch vs whole-file decision per model tier; preflight validation of patches before applying; never silently truncates or partially applies. In `str_replace`, an empty `old_str` creates the file or appends `new_str` (inserting a newline when needed), so long files can be written in parts.
- **Output-limit recovery** (`src/harness/react/output_limit.rs`): replies cut off by the output-token limit are never executed partially. Cut-off native calls get `{}` arguments in history and a not-executed error result; unclosed text-format calls are dropped before lenient repair. Cut-off or empty replies get model feedback (added to context, shown as a log line) instead of a silent retry or empty completion. The per-model output budget doubles within `max_output`, a 32,768-token ceiling and the remaining context; three consecutive cut-offs without a higher budget stop the turn with an actionable error, after all tool results are recorded.
- **Output budget by tier:** `ModelCapabilities::output_budget` (`src/model/model_trait.rs`) sets the request's `max_tokens`. Frontier-resource models use their declared `max_output`, bounded to half the context window; other resource tiers keep the tier default capped at `max_output`. `TierConfig::from_capabilities` uses the same rule for frontier models. The frontier prompt states the goal and completion criteria and leaves planning, delegation and verification cadence to the model; the mid and small prompts are unchanged.
- **Tool execution owns:** Streaming output capture, timeout enforcement, cancellation signal handling (SIGTERM→grace→SIGKILL), drain-after-exit; no tool execution blocks the ReAct loop indefinitely.
- **Cost budget owns:** Session cost cap enforcement (USD), per-turn soft warnings, fail-closed on unknown pricing; refuses new tool calls exceeding cap, lets in-flight work finish.
- **Tool owns:** Its own JSON schema, argument validation, execution, and result shaping. The permission layer wraps tool execution; tools do not bypass it.
- **Native tool recovery:** Unknown tools, invalid arguments and `run` spawn failures schedule a simpler next request with reduced native tool schemas, bounded by `fallback.max_retries_per_turn` (one by default, reset for each user turn). `[fallback].enabled` and `[fallback].normalize_tool_calls` can disable recovery and call normalization for controlled harness comparisons; argument-string repair can be disabled for isolated benchmark ablation with `OKEANOS_DISABLE_ARGUMENT_REPAIR=1`. All default to enabled. The reduced set includes `run` so command failures can be corrected. Native fallback history retains complete assistant-call/tool-result exchanges, provider reasoning metadata and validation errors, using the conversation's normal thinking-replay rules; it is never converted to text-tool messages. Repeat-call warnings retain schema diagnostics, and an unavailable `write` call points to the registered `edit` format. No missing file content is invented and no command is executed automatically. Provider argument strings that are not valid JSON have raw control characters and invalid backslash escapes inside strings repaired; anything else (including truncated JSON, which is never completed) reaches validation as the parser error, not as a call with missing fields.
- **Process arguments:** `run.command` is one executable name or unquoted path (including paths with spaces); `run.args` supplies separate literal arguments. The tool schema teaches this format and requires an explicit shell for shell syntax. Normal and simpler fallback requests include the host OS and execution CWD (the bound `run` directory, session scope, or process CWD, not an assumed project root). Text-tool prompts preserve argument descriptions; fallback prompts advertise only the reduced schemas and retain validation-error feedback in history. Foreground and background spawn failures retain the OS error and, for not-found errors, return host-appropriate argument/shell examples plus PATH/CWD guidance; Windows examples never recommend Unix executables. Calls are canonicalized where they arrive (native and text-tool), before they are recorded, validated or approved (`ToolRegistry::canonicalize`, `tool/aliases.rs`, `Tool::normalize_args`): other harnesses' tool names and argument keys map to the built-ins, and `run::normalize_command` turns a command line (POSIX quoting via `rules::split_script`), a list-form command or string `args` into an exact argv. Shell syntax (operators, redirects, expansion, builtins such as `cd`) runs through an explicit `sh -c` (Unix) or `cmd /C` (Windows). Deny/ask rules see into analysable `sh -c` scripts; `cmd`, PowerShell and unanalysable POSIX scripts are opaque, so they are denied while any `run:<pattern>` deny rule exists and always ask while any `run:<pattern>` ask rule exists. An existing file path or a Windows backslash path is never split. Approval and allow-list rules always see the argv that runs.
- **Permission layer owns:** The allow-list and approval decisions. No tool executes a write/delete/network operation without policy approval.
- **Session log owns:** Append-only durability. It is write-only after creation; snapshots reference log positions.
- **Snapshot store owns:** Git object writes via the `git` CLI; undo/redo cursor. It never mutates the working tree outside policy-approved operations.
- **Sub-agent delegation owns:** Agent profile registry (project + user config), sub-agent spawning lifecycle, per-sub-agent `ReactLoop` instances, tool subset selection, token budget child accounting, delegation depth enforcement, workspace isolation (`git worktree` for `branch` mode), approval routing between parent and sub-agent event channels. Child transcript events carry a `subagent_event` envelope, including in the session log; they never become parent messages on resume. Approvals, questions and their resolutions retain their prefixed ids and bubble up directly. The parent harness owns the delegation decision; each sub-agent owns its own loop execution. While background reports are outstanding, parent model text/thinking is buffered: tool-bearing replies are published normally, but a completion candidate is withheld and the model is called again with the collected reports before an answer is published.
- **TUI owns:** Rendering and **input loop for interactive mode**. In interactive mode, the TUI owns the input composer; user input triggers a single ReAct turn via the harness, then control returns to the TUI. The TUI does not run an autonomous loop — it drives the harness turn-by-turn. In headless/RPC mode, the harness runs the full ReAct loop autonomously. FleetView panel renders sub-agent status and provides steer/stop controls.
- **Headless/RPC owns:** Transport serialization (JSON over stdout/stdio/HTTP). Same event structs as the TUI renderer.

## Public vs private state

**Public (cross-subsystem, serialized):**
- `Message` (role, content, tool_calls, tool_call_id, ts)
- `ToolCall` / `ToolResult` (id, name, args, output, ok, duration_ms, truncated)
- `ApprovalRequest` / `Approval` (id, tool, args, decision)
- `Question` / `Answer` (id, question, options, allow_free_text / status, answer, option) — the `ask` tool's pause/resume pair, mirroring approvals
- `Todo` (id, title, done)
- `Status` (model, effective conversation tier and source, tokens_in, cache_read_tokens, tokens_out, estimated context used/cap, cost, elapsed, retries, mode, MCP availability and enabled-server names/tool counts)
- `Config` (model, provider, context_cap, max_iterations, max_elapsed_sec (per turn, no limit unless set), allow_list)
- `ModelCapabilities` (tool_calling, structured_output, thinking, max_context, max_output, temperature_supported, tier)
- `Tier` (small / frontier) — selects prompt template, tool subset, generation params
- `EditFormatHint` (diff / whole_file / str_replace) — per-model edit format selection
- `CostBudget` (session_cap_usd, per_turn_warning_usd, spent_usd) — opt-in cost enforcement
- `ToolResult` (id, name, args, output, ok, duration_ms, truncated, exit_code, timed_out, cancelled)
- Snapshot refs and log positions
- Session header (`id`, `cwd`, `version`, `started_at`)
- `ThinkingEvent` (optional, separate from visible message stream)

**Private (encapsulated within subsystem):**
- Harness: retry counters, in-flight ReAct iteration, loop-control flags, iteration counter, elapsed timer
- Config: resolved config layers, secret substitution cache
- Model: HTTP client, auth token, SSE buffer, provider config, capabilities, thinking buffer
- Permission: allow-list entries, session allow-always grants
- Context: rolling token estimate, cap threshold, model metadata table, tier, selected files, history turn cap, warning threshold
- Text tool parser: lenient parse state, repair rules
- Tool execution: streaming buffer, process handle, timeout state, cancellation token
- Cost budget: session spent, cap threshold, warning threshold
- TUI: scroll offsets, cursor blink state, focus ring, animation frame
- Session log: file handle, buffer flush state, session id
- Snapshot store: git repo handle, undo/redo cursor index
- Shutdown: signal registration, drain state, flush timeout

## Data flow

### Interactive mode (TUI-driven)

```
User types in composer
        │
        ▼
TUI (input loop) ──► Harness.run_turn(prompt) ──► Single ReAct iteration
        │                    │
        │                    ├─► Context (tiered prompt + skills/ + history + selective files, cap check, warnings)
        │                    ├─► Model (chat completion / stream; capabilities; thinking channel)
        │                    ├─► Text tool parsing (for models without native FC)
        │                    │         └─► Validate parsed calls against schema before execution
        │                    ├─► Edit format (diff/patch or whole-file per tier; preflight validate)
        │                    ├─► Permission (allow-list / approve)
        │                    │         ├─► Tool (execute, JSON schema or text-parsed)
        │                    │         │         └─► Tool execution (streaming, timeout, cancel)
        │                    │         └─► run: local process at boundary
        │                    ├─► Cost budget (check before tool call; refuse if over cap)
        │                    ├─► Session log (append JSONL)
        │                    ├─► Snapshot store (git, before destructive)
        │                    └─► Event stream (emitted during turn)
        │
        ▼
TUI renders events ──► Wait for next user input
```

### Headless/RPC mode (harness-driven)

```
User prompt / RPC request
        │
        ▼
CLI entry ──► Config load (global + project) ──► Mode (headless | rpc)
        │
        ▼
Harness (ReAct loop) ──► Autonomous: think → tool → observe → repeat
        ├─► Context (tiered prompt + skills/ + history + selective files, cap check, warnings)
        ├─► Model (chat completion / stream; capabilities; thinking channel) ◄──┐
        │                                                                       │
        ├─► Text tool parsing (for models without native FC)                    │
        │         └─► Validate parsed calls against schema before execution     │
        │                                                                       │
        ├─► Edit format (diff/patch or whole-file per tier; preflight validate) │
        │                                                                       │
        ├─► Permission (allow-list / approve)       │
        │         ├─► Tool (execute, JSON schema or text-parsed)   │
        │         │         └─► Tool execution (streaming, timeout, cancel)   │
        │         └─► run: local process at boundary │
        │                                           │
        ├─► Cost budget (check before tool call; refuse if over cap)            │
        ├─► Session log (append JSONL)              │
        ├─► Snapshot store (git, before destructive)│
        └─► Event stream (headless JSON / RPC)      │
                                                        │
        ▼                                               │
Headless/RPC (JSON over stdout/stdio/HTTP)            │
```

### Key differences

| Aspect | Interactive (TUI) | Headless / RPC |
|--------|-------------------|----------------|
| Loop driver | TUI (turn-by-turn) | Harness (autonomous) |
| Input | Composer (user types; while a turn runs `Enter` steers it through the `SteerInbox` (M45) and `Alt+Enter` queues prompts in `ui/prompt_queue.rs`, sent one at a time after the turn ends normally, M44) | CLI arg / RPC request |
| Turn control | One `run_turn()` per user prompt | Continuous until done/error/cap |
| Approval | Modal blocks composer | JSON event on stdout / RPC call |
| Exit | Ctrl+Q / `/quit` | Task complete / error / SIGINT |

- In both modes, the harness emits the **same event structs** (tui-design.md §7).
- The TUI is a **renderer + input driver** in interactive mode; a **passive renderer** in headless mode (not used).
- Approval requests pause the harness turn; the loop resumes on an `Approval` event (from TUI modal or RPC).
- Steering (M45): a message sent to a running turn is held in the `SteerInbox` until the loop reaches an iteration boundary, then becomes a user `message` event (`extras.steered`). A reply that would end the turn does not while a message waits. The TUI shows the waiting message itself; it is not an event until the loop takes it.
- Questions (M42) work the same way: the `ask` tool makes the loop emit a `Question` and pause until an `Answer` arrives (TUI question card, RPC `answer`, stdin JSON in headless `prompt` mode). Headless `auto`/`deny` and loops without an answer channel resolve it as `unavailable` so the model proceeds on its best assumption; interrupting the turn resolves it as `cancelled`. Both events are session-logged, which is how `--resume` repaints the `asked:` row.
- File previews (M40): after the gate (hooks, policy) allows or asks for `edit`/`write`/`delete`, `ReactLoop::authorize` calls `Tool::preview`, which runs the tool's own preflight without writing. The resulting `FileDiff` rides on the `ApprovalRequest` (when asked) and is broadcast as an ephemeral `diff` event once the call may run; renderers show it and never recompute it. A preflight failure is a `FileDiff` with `error`, not a missing diff.
- Context cap errors propagate as a terminal `error` event; the turn stops cleanly. Every run or turn that fails emits one (`ReactError::code` gives its code, `report_message` its text); sub-agent loops (delegation depth ≥ 1) don't, since they report through `subagent_error`. The loop also emits `context_warning` once per level when usage first reaches the warning (85%) and critical (95%) thresholds, re-armed after compaction.

### Sub-agent delegation data flow

```
Parent ReAct Loop (Harness)
    │
    ├─► todo.delegate(todo_id, agent_profile, prompt)
    │       │
    │       ▼
    │   AgentRegistry.resolve(agent_profile)
    │       │
    │       ├── Validate: profile exists, depth < max_depth, spawns < budget
    │       ├── Create: isolated Conversation, tool subset, TokenBudget child
    │       ├── WorkspaceHandle: inherit | branch (git worktree) | share
    │       └── Spawn: SubAgent { ReactLoop, parent_tx, approval_rx, depth+1 }
    │
    ├─► SubAgent runs autonomous ReAct loop (background task)
    │       ├─► Context (isolated, tiered prompt + selective files)
    │       ├─► Model (per-profile model override or inherit)
    │       ├─► Tool subset (profile allowlist/denylist)
    │       ├─► Permission (sub-agent's own policy; RequireApproval → parent)
    │       │       └─► ApprovalRequest emitted on PARENT's event_tx
    │       │       └─► Parent UI/RPC handles → decision → sub-agent approval_rx
    │       ├─► Cost budget (child tracker, enforced against parent cap)
    │       ├─► Session log (appends to parent's log with subagent_id tag)
    │       ├─► Snapshot store (parent's store; snapshots tagged with subagent_id)
    │       └─► Event stream: SubAgentProgress (periodic), SubAgentComplete (final)
    │
    └─► Parent receives SubAgentComplete
            ├─► Todo.complete(todo_id)
            ├─► ToolResult injected into parent conversation
            └─► Parent continues (async, non-blocking)

Key events (extend tui-design.md §7):
- SubAgentProgress { subagent_id, profile, tokens_used, status, depth }
- SubAgentComplete { subagent_id, todo_id, result: ToolResult, summary }
- SubAgentError { subagent_id, error }
- ApprovalRequest (bubbled from sub-agent) → handled by parent → Approval routed back
```

## Service boundaries

- **Model service boundary:** `Model` trait is the only seam. Providers implement it; the harness depends on the trait, not on `reqwest` types directly (adapters convert). `Model` trait is text-in/text-out as primitive; native JSON tool calling is an optional capability, not a requirement.
- **Model capability boundary:** `ModelCapabilities` is declared per-model (TOML override for local models); harness never guesses capabilities for self-hosted models.
- **Text tool parsing boundary:** Raw model output is parsed into tool invocations leniently, then validated against the tool schema before execution. Invalid calls return structured errors; never execute unvalidated calls.
- **Tool service boundary:** `Tool` trait + `ToolRegistry`. Built-in tools live in `src/tool/builtin/`; user tools register at runtime. Tool subset selected by model tier.
- **Permission boundary:** `Policy::check` / `Policy::check_call(tool, spec, args)` gate every write/delete/network/process call. `check_call` is the argument-aware entry point used by the loop: for `run` it matches command rules (`run:<program>[ <subcommand>]`) from the allow-list and session grants. Confinement of file mutations is enforced inside the tools by `tool::workspace`.
- **Config boundary:** Config is loaded once at startup (global + project layers), validated, then treated as read-only. Secrets are substituted at load time and never logged.
- **Shutdown boundary:** Signal handler owns SIGINT/SIGTERM; it flushes the session log, drains the ReAct loop, teardowns the TUI, then exits. No subsystem may block shutdown indefinitely. Headless, RPC and WebSocket modes stop the session logger only after the loop's last events are written; When stdin closes (or the client stops reading output), ACP marks every session closing (queued prompts are discarded and no new turn starts), interrupts running turns, denies permission prompts the client can no longer answer, waits for all sessions together under one 10 s deadline, then aborts any that remain, so a turn waiting on an approval that can no longer arrive cannot hold the process open. ACP skips input messages over 64 MiB and disconnects when more than 10,000 output messages queue behind a stalled stdout.
- **Transport boundary:** Headless/RPC transports (stdio JSON-RPC, optional HTTP) sit behind `HeadlessDriver`; the TUI has no transport dependency.
- **Persistence boundary:** `SessionLog` and `SnapshotStore` are the only subsystems that touch the filesystem/git outside the permission layer.

## Folder structure

```
okeanos/
├── .github/               # CI workflows (build, test, clippy, fmt)
├── assets/
│   └── themes/
│       ├── dark.toml      # design tokens, dark canvas
│       └── light.toml     # design tokens, light canvas
├── AGENTS.md              # agent instructions for working on this repo
├── CHANGELOG.md
├── CONTRIBUTING.md
├── docs/
│   ├── architecture.md    # this file
│   ├── roadmap.md         # milestones and roadmap
│   └── design/
│       ├── product-spec.md  # product definition and requirements
│       └── tui-design.md    # visual design (art direction, tokens, parity map)
├── src/
│   ├── main.rs            # thin entrypoint: parse, init tracing, dispatch
│   ├── prelude.rs         # shared imports for the binary's modules
│   ├── wiring.rs          # ActiveModel, build_policy/hooks, MCP/skill/memory registration
│   ├── commands/          # doctor, sessions, stats_export_replay, models, mcp, trust, init
│   ├── modes/             # interactive, headless, acp, rpc, rpc_ws
│   ├── lib.rs             # harness crate root (public API)
│   ├── cli.rs             # clap derive definitions
│   ├── config/
│   │   ├── mod.rs         # Config, ConfigLayer, load/walk-up
│   │   ├── secret.rs      # {env:VAR} / {file:path} substitution
│   │   └── agent_profile.rs  # AgentProfile, AgentRegistry (M27)
│   ├── harness/
│   │   ├── mod.rs
│   │   ├── react/         # mod.rs orchestration; setup, prompt, model_call, text_tools, recording
│   │   ├── policy.rs      # approval policy wiring
│   │   ├── error.rs       # HarnessError (thiserror)
│   │   └── subagent.rs    # SubAgent, SubAgentHandle, spawning, bubbling (M27)
│   ├── model/
│   │   ├── mod.rs
│   │   ├── trait.rs       # Model trait, ModelCapabilities, Tier
│   │   ├── openai.rs      # OpenAI-compatible/OpenRouter provider
│   │   ├── openai_native.rs     # OpenAI Chat Completions (native)
│   │   ├── openai_responses.rs  # OpenAI Responses API (stateless, encrypted reasoning replay)
│   │   ├── anthropic.rs / google.rs  # Messages / Generative AI adapters
│   │   ├── registry.rs    # ProviderKind/WireApi; the only place config becomes a model
│   │   ├── catalog.rs     # models.dev-derived catalog: bundled assets/models.json + 24h user cache (context, output, vision, reasoning, input/output/cache prices, and a coding percentile from the per-model benchmarks; tier derived from the percentile, or from capabilities without one)
│   │   ├── metadata.rs    # per-model context window + cost table + tier defaults
│   │   ├── text_tool.rs   # lenient text-based tool call parsing for non-native FC models
│   │   └── mock.rs        # MockModel (test-only, cfg(test) or test feature)
│   ├── tool/
│   │   ├── mod.rs
│   │   ├── trait.rs       # Tool trait, ToolSpec
│   │   ├── registry.rs    # ToolRegistry (tool subset by tier)
│   │   ├── edit/          # diff/patch + whole-file fallback, preflight validation
│   │   ├── diff.rs        # FileChange previews → FileDiff (unified hunks via `similar`), parse_unified (M40)
│   │   ├── execute/       # interruptible process execution, streaming, timeout
│   │   └── builtin/
│   │       ├── todo.rs    # extended with Delegate action (M27)
│   │       ├── read.rs
│   │       ├── outline.rs  # line-based source/Markdown outlines (M48)
│   │       ├── write.rs
│   │       ├── delete.rs
│   │       ├── run.rs     # local process at permission boundary (M29 hardened)
│   │       ├── remember.rs # durable memory writer, Write category (M28)
│   │       ├── grep.rs
│   │       └── web_fetch.rs # bounded HTTP(S) retrieval and readable text (M50)
│   │   └── workspace.rs   # writable-root confinement for write/edit/delete (M29)
│   ├── cost/
│   │   └── budget.rs      # session cost cap, per-turn warnings, fail-closed pricing
│   ├── perm/
│   │   ├── mod.rs
│   │   ├── policy.rs      # Policy, allow-list
│   │   └── approval.rs    # ApprovalDecision, session grants
│   ├── context/
│   │   ├── mod.rs
│   │   ├── conversation.rs
│   │   ├── cap.rs         # hard context cap, ContextCap error
│   │   ├── tokens.rs      # approximate token counter, CostEstimate
│   │   ├── tier.rs        # model tier → prompt template + tool subset + generation params
│   │   ├── selective.rs   # selective file inclusion (ripgrep symbol scan, pure Rust)
│   │   ├── memory.rs      # instruction-file hierarchy + MEMORY.md index loading (M28)
│   │   └── warnings.rs    # context window warnings before hard cap
│   ├── session/
│   │   ├── log.rs         # append-only JSONL
│   │   ├── header.rs      # session id, cwd, version
│   │   └── resume.rs      # --resume <id>, per-project storage in the user data dir
│   ├── snapshot/
│   │   ├── mod.rs
│   │   ├── store.rs       # git-CLI snapshot store
│   │   └── undo_redo.rs
│   ├── ui/
│   │   ├── mod.rs
│   │   ├── theme.rs       # design tokens from assets/themes/
│   │   ├── layout.rs      # responsive grid per tui-design.md §4
│   │   └── components/    # conversation, modal, status_bar, fleet_view (M27), …
│   └── events.rs          # shared event structs (Message, ToolCall, Approval, SubAgentProgress, …)
├── Cargo.toml
├── rust-toolchain.toml
├── .gitignore
└── LICENSE
```

## ReAct modules and session workspace execution (M51–M52)

M51 shipped as a behavior-preserving refactor. M52 shipped independently as a patch correction to ACP workspace execution. Scope and regression coverage are in [roadmap.md](roadmap.md#shipped-correct-acp-workspace-scope-m52-in-0433).

### M51: smaller, concern-oriented ReAct modules

`ReactLoop` remains the single owner of agent progress. Its declaration, fields and turn orchestration stay in `src/harness/react/mod.rs`; inherent implementations are in private child modules. `ReactError`, `FallbackConfig` and `ReactConfig` are re-exported from `harness::react`, preserving their public paths. No new traits, service locator or parallel state machine were introduced.

| Change concern | Current home under `src/harness/react/` |
|---|---|---|
| Public loop types | `error.rs`, `config.rs`; `LoopDecision` remains in `mod.rs` |
| Construction, configuration and accessors | `setup.rs` |
| Turn orchestration, prompt/stop hooks and `ReactLoop` fields | `mod.rs` |
| Prompt/request assembly and context breakdown | `prompt.rs`; `steer.rs` and `compaction_glue.rs` retain their lifecycle logic |
| Provider calls and streaming | `model_call.rs`; provider retry behavior remains distinct from tool recovery in `recovery.rs` |
| Text-tool adaptation | `text_tools.rs`; calls continue through `dispatch.rs` validation/execution |
| Events, persistence, snapshots and tool-result recording | `recording.rs` |
| Behavioral tests and fixtures | `tests/{turns,model_calls,ask,checks,parallel,steering,prompt,recording}.rs`; shared fixtures live in `tests/common.rs` |

The short concern-to-module index is at the top of `react/mod.rs`. Moved methods and helpers are private or `pub(super)`; the crate's public API is unchanged. Tests moved with their concerns rather than remaining in one large inline module.

State lifetimes were checked separately; no fields were regrouped. `run_turn_inner` resets `iteration`, `start_time` and `stall`, and both top-level entry paths initialize per-turn recovery through `begin_recovery_turn`. `iterate` clears and consumes `last_call`; `model_call.rs` resets `last_truncated` per request. Retry and token totals, conversation, cost/session services, and approval/answer routing retain their existing lifetimes.

The optimization target is the source and tests read to make a change, not the number of Rust files. M51's before/after representative read-set measurements are recorded in the roadmap using UTF-8 file bytes and include the shared loop module, test index and fixtures. This work changes neither runtime prompts nor M46's prompt/schema budgets.

### M52: session-scoped workspace execution

`acp_new_session` validates and captures a distinct `WorkspaceScope` before creating tools. The built-in registry remains the sole tier selector; its workspace-aware built-ins carry the scope in their instances. Relative file operations resolve from the canonical `session/new.cwd`; `run` and background jobs use the same session CWD, roots, sandbox policy and environment allowlist. Each session has a private job manager. Exec-policy rules are loaded for that session's project root and supplied directly to its policy, not installed process-wide.

The scope is passed through read, search, write, edit, delete, foreground process, sandbox and background-job tools. Invalid session directories or extra writable roots fail session creation. No process-global CWD or root mutation is used to switch between concurrent ACP sessions. Sub-agent tools deliberately rebind to the selected inherit/share/branch workspace; extra configured roots, sandbox settings and secret protections are retained, while a parent's workspace root is not carried into branch/share scope.

Project configuration is not reloaded per ACP session: launch-time layering remains unchanged. Project exec-policy files are loaded relative to each session workspace, respecting that project's trust status, then included in the session's policy without altering process-global policy state. The mock-provider ACP regression exercises real read/write/edit/delete/run tools; focused scope tests cover isolation, invalid roots and child workspace rebinding. A temporary global-root update in `acp_new_session` is not a valid fix because sessions can remain live concurrently.

## Per-model reasoning levels (M53)

Implemented in v0.44.0. Requirement: FR-83 in [product-spec.md](design/product-spec.md); UI: [tui-design §5.12a](design/tui-design.md); milestone notes: [roadmap.md](roadmap.md#shipped-per-model-reasoning-levels-m53-in-0440).

| Concern | Where |
|---|---|
| Opaque `ReasoningLevel` and capability list | `src/model/model_trait.rs`; `Config::build_capabilities_base` resolves model override > provider declaration > the cached provider listing's `ListedModel.reasoning_levels` > no levels (no bundled model table) |
| Config and request shaping | `src/config/mod.rs` validates declared levels and `{level}` templates; adapters in `src/model/` shape native requests; OpenAI-compatible requests use configured `reasoning_body`, top-level `reasoning_effort`, or OpenRouter's `reasoning.effort` shape |
| CLI/runtime control | `--reasoning` is checked by `src/wiring.rs`; session-local `ReasoningControl` in `src/harness/react/reasoning.rs` applies the choice on the next model call and resets an unsupported choice on model switch |
| UI and RPC | `/thinking` picker in `src/ui/components/reasoning_picker.rs`; `status.reasoning` in `src/events.rs` is shared with the status bar and headless/RPC streams; `set_reasoning` is registered by both RPC transports |

Reasoning selection is session-only and never persisted to config. `default` means no reasoning parameter. No dependency was added, and the harness dependency boundary is unchanged.

## Session restore from the TUI

Requirement: FR-86 in [product-spec.md](design/product-spec.md); UI: [tui-design §5.12b](design/tui-design.md). The TUI never owns the conversation, so restoring is a request the loop owner applies, like `/model`.

| Concern | Where |
|---|---|
| Listing | `SessionManager::list_sessions` already reads the project's storage root (and the legacy folder); `SessionInfo.preview` is filled in the same pass from the first user message |
| Picker | `src/ui/components/sessions_picker.rs` is an overlay holding the rows and, after `Enter`, the chosen session id. `TerminalApp::take_session_restore` hands it to the owner; the TUI itself does not read or replace any session state |
| Applying | `run_tui_and_loop` in `src/modes/interactive.rs` loads the events (`load_session` + `replay_events`), ends the current log and starts a new one, calls `ReactLoop::restore_history` (rebuilds the `Conversation` messages under the cap, drops a pending background compaction, emits `status`), `TodoList::replace` for the shared todo list, and `TerminalApp::show_restored_session` to redraw the conversation, todo and fleet panes |
| Kept | Snapshot store, cost tracker, policy, model and tools: they belong to the working tree and the process, not to the conversation |

Restoring starts a new log like `--resume` does, through `SessionManager::resume_session` (every resume path uses it, including headless and RPC): the new log begins with a copy of the chosen session's events, timestamps kept, so it stands alone and a later resume restores the whole conversation. The chosen session's log is left untouched; if the copy fails, the partial file is deleted and the running session stays active. No dependency was added.

## Capabilities from the model listing (M54)

Requirement: FR-84 in [product-spec.md](design/product-spec.md); milestone notes in [roadmap.md](roadmap.md#shipped-capabilities-from-the-providers-model-listing-m54).

| Concern | Where |
|---|---|
| Listing with metadata | `src/model/list.rs`: `list_model_entries` keeps optional metadata; `parse_model_ids` remains as the id-only compatibility API |
| Provider parsers | `src/model/list.rs`: OpenRouter, Anthropic and Google shapes plus common OpenAI-compatible aliases and configurable `listing_fields`; `ListedModel` keeps absent values distinct from false/zero |
| Per-provider cache | `src/model/list.rs`: one file per hashed normalized base URL under `<cache dir>/okeanos/listings/`; API keys are neither stored nor included in the hash; stale entries refresh asynchronously |
| Layering | `Config::build_capabilities_base` in `src/config/mod.rs`: tier defaults < catalog < listing < `[model.capabilities]`/model limits < `[models."<id>"]`; required context/tool fields fail closed |
| Runtime switch | `switch_model` in `src/modes/interactive.rs` uses the required-capability resolver; the picker (`src/ui/components/model_picker.rs`) excludes non-chat entries and refreshes the cache |
| Prices | `ConfiguredPricingProvider` in `src/wiring.rs` overlays provider-specific listing prices above catalog prices and below `[models."<id>"]` rates |

The harness `lib` still never depends on `ui`, `headless` or `cli`, and no dependency is added. A gateway with unusual field names is handled by `listing_fields`, so it needs a config edit and no code. Listings are untrusted: invalid integers, booleans and prices remain unknown, and an output limit larger than context is discarded. Startup uses cached data first, schedules missing/stale listings in the background, and makes at most one bounded fetch for an uncached selected model whose required capabilities are missing (without a duplicate background request).

`ListedModel.name` retains an optional display label independently of `id`: common `display_name`/`displayName` aliases, Anthropic `display_name`, Google `displayName` (never its resource `name`), and OpenAI-compatible `name`. Custom paths use `listing_fields.display_name`. Empty/non-string names stay unknown and control characters are removed. Old cache files without names still deserialize. The TUI resolves status labels using its configured model selection (including any named-provider prefix), since `status.model` carries the wire ID. Labels come from the selected provider's cache, never another provider with a matching ID; JSON status and model routing remain ID-based. Visual and editing behavior is specified in tui-design.md §5.

## Proactive clarification (M55)

Requirement: FR-85 in [product-spec.md](design/product-spec.md); milestone notes in [roadmap.md](roadmap.md#proactive-clarification-m55).

The model detects ambiguity in user requests and uses the built-in `ask` tool to clarify before acting, rather than guessing and iterating. This builds on the M42 `ask` tool infrastructure.

| Concern | Where |
|---|---|
| System prompt guidance | `assets/prompts/{mid,frontier}_system_prompt.txt`: explicit instructions for when to ask clarifying questions |
| Ambiguity heuristics | System prompt includes evaluation criteria: multiple interpretations? wrong guess = rework? user can easily provide info? |
| Calibration / session memory | `src/harness/react/ask.rs`: `clarification_memory` HashMap stores normalized question patterns → resolved user answers to avoid re-asking (excluding generic confirmations) |
| Question handling | `src/harness/react/ask.rs`: `handle_ask` checks memory before emitting `Question` event |
| Integration tests | `src/harness/react/tests/proactive_clarification.rs`: integration tests covering provider label ambiguity, multiple providers, no over-asking, session memory, generic confirmations, max one per turn, free text, and dismissed questions |

The system prompt includes explicit instructions for when to ask:
- When a requirement has multiple valid interpretations (e.g., "should this work for X or Y?")
- When a user-facing label/name is needed but not specified
- When a config choice affects behavior and the user hasn't expressed a preference
- When the model would otherwise need to make an assumption about intent

Before executing a tool call or making a design decision, the model evaluates:
1. Are there multiple reasonable ways to interpret this request?
2. Would a wrong guess require significant rework?
3. Is the missing information something the user can easily provide?

If yes to all three, the model formulates a focused question using `ask` (always preferring `ask` over listing numbered options in prose, and asking before creating todos or editing files) with 2-4 concrete options. `allow_free_text` defaults to `true` so the UI automatically appends "Other…" unless the caller explicitly sets `allow_free_text: false`. Plan mode (`PLAN_MODE_NOTE`) likewise instructs the model to clarify ambiguous requirements with `ask` before calling `exit_plan`.

Calibration to avoid over-asking:
- Questions are only triggered for *actionable* ambiguities (where the answer changes the outcome)
- Maximum 1 clarification per turn unless the user's answer introduces new ambiguity
- The model prefers concrete options over open-ended questions
- Repeated identical non-generic questions are answered transparently from session `clarification_memory` so the user is not re-prompted

Headless/RPC parity: `question`/`answer` events work identically; the model can ask in any mode. The TUI question card (M42) renders the options. No new event types or UI elements.

## Security model

Audit findings reviewed and deliberately not fixed are recorded in [audit-triage.md](audit-triage.md).

1. **Safe by default:** No write, delete, or network operation executes without policy approval. Read-only operations (read, grep, todo list) run without confirmation.
2. **Allow-list:** Commands (for `run`, as `run:<program>[ <subcommand>]` rules), hosts (for model provider), and tool names are checked against an allow-list; defaults deny. File mutations are confined to the workspace roots (see 12).
3. **Confirm-before:** write/delete/network require explicit allow (TUI modal or RPC approval). `allow-always` grants are session-scoped and recorded in the session log.
4. **Permission boundary for processes:** The `run` tool executes a program directly (no shell) inside the permission layer; its category is `Process` (M33, gated like `Network`). `allow-always` on `run` is scoped to the command and refused for risky commands (shells, interpreters, sudo, rm, curl/ssh, `git push`…). The child gets a closed stdin and a scrubbed environment (secret-looking variables removed), or — with `permissions.env_allowlist` — only a baseline plus the listed names. When the model runs `sh|bash|zsh|dash|ash|ksh -c "<script>"`, the script is split into simple commands (`&&`, `||`, `;`, `|`, `&`, newline; quote-aware): `deny`/`ask` rules match any segment, `allow` rules/grants require every segment to be allowed, and scripts that cannot be analysed (command substitution, subshells, redirections, variable command words, keywords) are never auto-allowed. Opaque shells (`cmd`, `powershell`, `pwsh`, unanalysable POSIX `-c` scripts, also when nested) are denied while any `run:<pattern>` deny rule exists and always ask while any `run:<pattern>` ask rule exists, since they could hide a matching command. Allow rules and grants match the executable name, so they never cover a command named by path (`./cargo`, `C:\tools\git.exe`): those ask every time. Path rules (`read:/abs/**`) resolve relative paths against the session workspace the tools use (ACP session or TUI worktree), not the process CWD. Rules also come from `exec-policy.toml` files (`src/harness/exec_policy.rs`): user `$XDG_CONFIG_HOME/okeanos/exec-policy.toml` and project `.okeanos/exec-policy.toml` (part of the trust fingerprint; untrusted → `deny`/`ask` only). By default there is **no OS-level sandbox** — an approved command runs with the user's full privileges; enable one with `permissions.sandbox` (item 14).
5. **No secrets in logs:** `tracing` events must not log API keys, auth headers, or tool args containing secrets; args are redacted by default in log output.
6. **Git sandbox:** Snapshots are taken only inside the session's working directory; the snapshot store runs only its own fixed `git` subcommands, never arbitrary git commands outside policy.
7. **Static binary reduces supply-chain surface:** No libgit2/openssl FFI (the `git` CLI for git, rustls for TLS), minimizing native dependencies.
8. **Sub-agent isolation:** Sub-agents inherit parent's permission mode but receive a tool subset per profile (allowlist/denylist). They cannot escalate privileges beyond their profile. `branch` workspace mode uses `git worktree` for filesystem isolation; `share` mode uses a shared directory with path-scoped access.
9. **Approval bubbling:** Sub-agent approval requests route to parent; parent's decision is the only authority. Sub-agent cannot bypass approval by spawning children (depth limit enforced at spawn). Questions bubble the same way (M42): a sub-agent's `ask` reaches the user through the parent's event stream, answers return by id prefix, and a sub-agent whose parent cannot receive answers has no `ask` tool. A question is not a permission: answering one never grants a tool call.
10. **Token budget accounting:** A sub-agent runs with its own `CostTracker` (no USD cap) bounded by the profile's turn/token limits; its real spend is added to the parent's tracker when it finishes, so the parent's session cap applies. Global spawn budget (default 64) and a concurrency cap (4) prevent resource exhaustion.
11. **Plan mode:** In plan mode (read-only) the model calls `exit_plan(plan)`; the plan is saved to `.okeanos/plans/` and shown for approval, and on approval the mode switches to accept-edits.
11. **Instruction files and memory are untrusted-ish input:** `AGENTS.md`/`CLAUDE.md` and memory files from a cloned repo enter the system prompt, like in other agents; they cannot widen permissions because every tool call still passes `Policy::check`. They are plain files, not a new config source: they carry prose for the model and never change okeanos settings. `remember` is Write-category (approval required), slugs file names, and refuses to write outside the memory directories. Memory is never loaded from outside `<project_root>/.okeanos/memory/` or the user config dir. Project instruction files and the project `MEMORY.md` must resolve inside the project root; a symlink leading elsewhere is skipped with a warning.
12. **Workspace confinement (M29, M52):** `write`, `edit` and `delete` reject paths outside the project root and `permissions.extra_write_roots` (symlinks/`..` resolved first), and always protect `.git/**`, `.env`/`.env.*` and the roots themselves. ACP uses the same checks against a private per-session root set; reads are otherwise unrestricted. This guards against model mistakes and path tricks; it is not a sandbox against an approved `run` command. The argument-aware `guard_run` check is best-effort: it covers common file commands and the `>`/`>>` redirections of `sh`/`bash`/`zsh`/`dash`/`ash`/`ksh`/`cmd`/`powershell`/`pwsh` scripts (descriptor duplication and null devices are not file writes), while interpreters and VCS commands can still write anywhere. Only the OS sandbox (item 14) actually confines `run`, so enable it wherever a backend exists. `--root` makes the process CWD the project root, so relative paths and unscoped `run` commands resolve the same way the checks resolve them. `read`, `write` and `edit` repeat their check on the object actually opened or created (`fsio::opened_path`: the handle's final path on Windows, resolving reparse points; a resolved path proven to name the open inode on Unix), so a path re-pointed after the first check cannot redirect the I/O. Windows has no confinement backend yet (Job Objects only kill the process tree).
13. **Process containment (M29):** timeouts and cancellation kill the whole process tree (Unix process group; Windows Job Object via `windows-sys`, a pure-Rust bindings crate). On Windows `run` and verification children start suspended, join the Job Object, then resume; a child that cannot join is killed and the launch fails. Default timeout 120 s. Output capture is memory-bounded.
14. **OS sandbox (M30, opt-in):** `sandbox = "read-only"` makes the whole filesystem read-only for `run` children (private `/tmp`); `"workspace-write"` additionally allows writes under the workspace roots (project root + `extra_write_roots`), with `.git` and `.env*` kept read-only. Network is off unless `sandbox_network = true`. Approvals still apply first; the sandbox is a second, OS-enforced layer. If the mode is not `none` and the platform helper is missing or unsupported (Windows, no `bwrap`), `run` **refuses to execute** rather than silently running unsandboxed. Landlock/Windows AppContainer are future work.
15. **Web fetch (M50):** `web_fetch` is Network-category and available only in mid/frontier registries. It uses the shared `Policy::check_call` gate; `web_fetch:<hostname>` rules match the URL host, and every redirect target must independently resolve to `Allow` (approval for the starting URL does not authorize a new destination). It disables environment proxies, manually follows at most five redirects, resolves and pins each hostname's addresses, and rejects private, loopback, link-local, special-use and known metadata destinations unless that host is explicitly allowed by policy. Connect, total-request and response-body limits bound time and memory. HTML is converted to readable text in pure Rust and returned inside an untrusted-content wrapper; no result cache or new event type is used.
### Durable memory data flow (M28)

1. **Startup:** `ProjectContext::load(project_root, cwd, tier, &MemoryConfig)` reads the instruction files (user dir, then root→CWD) and, for mid/frontier tiers, the two `MEMORY.md` indexes. Each source is size-capped; truncation appends a notice naming the file.
2. **Prompt assembly:** `build_system_prompt_with_context` appends, after tier prompt and skills: `## Project instructions` (one labeled block per file), then `## Memory` (index lines + how to `read` topics / `remember`). The result is fixed for the session, so the cached prefix never changes mid-session.
3. **Compaction:** instructions/memory live in the system prompt, outside the compactable history, so they are re-sent verbatim after every compaction and never summarised away.
4. **Write:** `remember` → `Policy::check` (approval) → write `<scope dir>/<slug>.md` + upsert the index line. Takes effect next session.
5. **Out of scope (deferred):** sub-agent inheritance of instructions/memory, background memory extraction/consolidation, session titles/search, `--continue`, dedicated todo-state log events.

### Context breakdown (M46)

`Conversation::estimate_request` counts the assembled `ModelMessage`s with `TokenCounter`, includes native schemas from the live `ToolRegistry::specs`, and reports a shared `ContextBreakdown` snapshot immediately before each model request. The snapshot includes per-tool schema costs and the prompt-source detail (instruction files, memory index and skills index); those source rows are included in the system-prompt total and are not added again. `/context` renders the snapshot through the existing `log` event; JSON-RPC and WebSocket RPC `context` return the same structured estimate. Small-tier prompt/schema regression ceilings live with the context-report tests and their measured values are recorded in the roadmap.

### Cache-aware cost (M47)

`model/catalog.rs` downloads two models.dev documents: `api.json` (metadata and prices) and `models.json` (per-model benchmarks; labs outside the first-party list join from it with capabilities but no prices, and a model whose id ends in parameter-count tokens also answers to its short name when that name is unambiguous). Both must download, or the refresh is rejected so the ranks are never silently dropped. `coding_percentiles` ranks each model within every (benchmark, version) group of at least five models on a fixed list of coding benchmarks, and the mean of its ranks becomes `coding_percentile`; the bundled file is regenerated by `okeanos models update --out assets/models.json`. `catalog::merge` keeps a bundled rank when an older cache has none. It maps models.dev `cost.cache_read` and `cost.cache_write` into `ModelPricing`; `[models."<id>"]` user config can override input, output and cache rates for custom or catalogued models. `CostTracker` prices uncached input separately from the reported cache-read/write subsets. If a cache rate is absent, cached tokens use the plain input rate and a warning is logged; unknown base model pricing is fail-closed only when a session cap is set (otherwise it estimates $0 with one warning). Session spending and the once-per-turn warning use the resulting estimate. `ReactLoop` accumulates provider-reported cache reads and includes `cache_read_tokens` in the shared `Status`, so TUI and headless/RPC stay in parity.

### Large-file outlines (M48)

`read` accepts `outline: true` to list line-numbered declarations or Markdown headings without returning source bodies. `src/tool/builtin/outline.rs` uses lazily compiled, line-based Rust regex patterns for Rust, Python, JavaScript/TypeScript, Go, Java, Kotlin, C#, C/C++ and Markdown; it adds no dependency or native code. The option reuses `read`'s secret-file guard, 20 MiB file limit, read-result TTL cache and write invalidation, and applies the standard head/tail output cap. Unknown file types and non-UTF-8 files return clear errors. Since this extends the existing `read` schema rather than adding a tool, it is available to every tier, including small; the M46 schema budget test records the measured increase.

### Web fetch (M50)

`web_fetch` is registered only for mid/frontier tiers and uses the existing `reqwest` rustls dependency. It parses HTTP(S) URLs, resolves and pins addresses to prevent DNS rebinding, disables environment proxies, manually follows at most five redirects, and re-checks each destination with the configured policy. Non-global addresses and known metadata hostnames are rejected unless the corresponding host is explicitly allowed. A total timeout and 1 MiB streamed-body limit bound requests; only HTML, text, JSON and XML are accepted. HTML is converted to readable text in the in-tree pure-Rust renderer. Results are marked as untrusted web content and use the standard tool-result byte cap; no cache, UI, RPC or event additions are needed.
## Weak-model support (M38)

- **Provider setup reload:** Setup persists and emits the selection as `<configured-provider>/<provider-local-id>`, using the same provider section name for routing and status-bar display-name lookup; the provider-local id remains unchanged, including any slashes. The config loader rejects legacy `[provider]` with explicit migration guidance instead of silently ignoring it; `init` generates the named-provider format. Saving provider configuration applies the selected model's startup settings to the running ReAct loop before emitting status: tier and source, generation parameters, context cap, prompt and model-dependent tools. History, todos and non-model tools stay in the session. An ordinary `/model` switch uses the same reload and persists the last selection, removing stale model-wide settings when the name changes while preserving per-model overrides and secret references. Provider removal is sent from the modal to the interactive session owner, which refreshes all tabs, cancels matching in-flight turns and replaces their models with the unavailable stand-in before another prompt can run. Authentication failures identify rejected credentials and advise checking the key and base URL; listing a public model catalog does not validate credentials.
- **Tier source of truth:** `tool::builtin_registry(tier, …)` decides tools; `context::tier::TierConfig` only carries generation params, selective-context limits, thinking replay and the per-tier tool output cap. Prompts under `assets/prompts/` are style/rules only (no tool lists).
- **Edit forgiveness:** `tool/builtin/edit.rs` — exact match → whitespace-insensitive line match (unique only) → closest-region hint on failure.
- **Argument checking:** `harness/react/dispatch.rs` validates args against the tool schema before execute (`tool::schema_check`), producing field-level errors with an example call.
- **Verification:** `harness/react/verify.rs` runs `[verify].command` after successful write/edit and appends a bounded summary. The command gets the same scrubbed environment as `run` (`permissions.env_allowlist` / `OKEANOS_RUN_INHERIT_ENV=1` are the explicit exceptions).
- **Stall detection:** `harness/react/dispatch.rs` keeps a short window of call signatures + failure classes (oscillation, repeated failure) on top of the identical-call check.
- **Weak-model recovery:** text-only requests convert prior tool calls/results to text and user-role messages before provider serialization; reduced fallback prompts retain the latest non-steered task plus bounded project instruction, memory and skills indexes. Background-job polling has a larger finite stall budget that resets on reported progress, harness-generated nudges are excluded from learned tier scoring, read-output caps suggest paging, and `okeanos models reset-tier <MODEL>` removes only the named cached tier profile.
- **Goal pin:** `harness/react/mod.rs` appends a transient reminder message to the request (not persisted) for the small tier.
- **Compaction scaling:** `CompactionConfig::scaled_for_window(window)` clamps token budgets to window fractions.

## Weak-model support, part 2 (M39)

- **Verified retry (M39a):** `[verify] on_fail = "retry"`, `retry_after`, `max_rollbacks`. `harness/react/recovery.rs` records the files `write`/`edit` changed since the last good point (paths only), counts consecutive verify failures and, at `retry_after`, calls `SnapshotStore::restore_files(snapshot, paths)` (path-scoped restore: files absent from the snapshot are deleted; nothing else is touched, never a `reset --hard`). The good point is the last snapshot taken after a passing verify. The model gets one message (reverted paths, bounded last failure output, "choose a different approach"); each rollback is a `Log` event prefixed `[rollback]`. Without snapshots it behaves as `report` and `doctor` warns.
- **Candidates (M39b):** `[verify] candidates = k` (1–5). After a rollback-eligible failure, `recovery.rs` asks the model (higher temperature, tool-less, same context + failure output) for up to `k` alternative edit calls, applies each from the restored state and keeps the first whose `verify` passes; otherwise restores and reports. Each attempt is a `[candidate]` `Log` event.
- **Per-model overrides (M39c):** `[models."<id>"]` → `config::ModelOverride` (`deny_unknown_fields`), resolved by `Config::model_override(id)` (exact id, then the most specific glob). Applied in `build_capabilities` (tier, edit_format, native_tools), `wiring::apply_cli_overrides` (temperature) and `ReactLoop::with_model_overrides` (tool_output_cap, max_parallel_tools, verify_tiers). `models` is dropped from untrusted project config except `max_parallel_tools = 1`. `okeanos models show <model>` prints effective values with their source.
- **Eval suite (M39d):** `eval::weak_model_suite()` builds the fixed task set from embedded fixtures (written to a temp dir; no network). `okeanos eval --suite weak-model [--model M] [--compare]` writes/compares `.okeanos/evals/<model>.json` (`EvalReport` + pass rate, tool-call validity, iterations, tokens, stalls). Session stats count validity/stalls from `[stall]`/`[invalid-call]` `Log` events and tool results.
- **Behaviour-based tier (M39e):** `harness/react/recovery.rs` counts calls against failed ones (schema failures, unknown tools, text-parse failures, stalls, edits that did not apply, and the same failing call `REPEAT_FAILURES` times in a row; `run` and permission denials are excluded; `Recovery::note_outcome`). Below `MIN_VALIDITY` after `MIN_CALLS` the loop lowers the tier once per step (`tool::tier::downgrade_registry`, `Conversation::lower_tier`: tools, tier prompt, caps, goal pinning; the simplified `edit` keeps its session workspace scope and is only swapped in where an `edit` already exists), emits a `[tier]` notice and records the downgrade via `model::profile::save_to` (`<cache>/okeanos/model_profiles.json`, at most one session count per session). A learned tier applies at startup only after downgrades in `CONFIRM_SESSIONS` (2) separate sessions, so one bad session or harness bug cannot demote a model permanently; legacy bare-tier entries count as one unconfirmed session. `wiring::apply_cli_overrides` reads it back only when no explicit tier is configured. It never raises a tier. Catalog/listing tiering (`catalog::tier_for_capabilities`) ranks by the coding percentile when there is one (Small below `SMALL_BELOW_PERCENTILE`, Frontier at or above `FRONTIER_MIN_PERCENTILE` with a 128k+ window, Mid otherwise). Without a rank it falls back to price and window: a price under $1/M output is Small only for windows under 128k, and cheap large-window open models start at Mid. Those fallback tiers are low confidence (`classifier::LOW_CONFIDENCE`) and trigger the one-time tier prompt.
- **No model-name tables:** tiers, reasoning support and reasoning levels come from catalog and provider-listing metadata or config, never from lists of model or family names. For a model nothing describes, `model::classifier` uses only generic size hints in the id (a parameter count such as `70b`, a context hint such as `32k`) and otherwise defaults to Mid at low confidence. Catalog tiers are derived from benchmark ranks, which are data and not names. The OpenAI adapters treat a model as a reasoning model (no sampling params, `max_completion_tokens`, effort) when its capabilities declare `thinking`, not by id prefix.

## Observability, tracing and evals

- **Logs** go to stderr (never stdout); in TUI mode only to `OKEANOS_LOG_FILE`.
- **Span trace:** `--trace[=PATH]` or `OKEANOS_TRACE` writes JSONL spans (`run`, `iteration`, `model_call`, `tool_call`, `compaction`) to `.okeanos/traces/`.
- **Session log** records `RunMeta` (version, model, prompt/tool hashes) and a per-attempt `ModelCall` (TTFT, latency, usage, cost, errors). `Token`/`Thinking`/`ToolOutput` deltas are not persisted. Lines are scrubbed of secrets; set `OKEANOS_LOG_REDACT=0` to disable.
- **OTLP export (optional):** build with `--features otel` and set `OTEL_EXPORTER_OTLP_ENDPOINT`; the same spans are sent over OTLP/HTTP.
- **Commands:** `okeanos stats|export|replay <session>` and `okeanos eval <suite.json> [--baseline F] [--out F]` (or `--suite weak-model|frontier`, see M39). Eval runs tasks on fixture copies, optionally replaying a recorded session via `OKEANOS_REPLAY_SESSION`. The `frontier` suite has harder multi-file tasks with traps (a renamed key that history must keep, a re-export, a scoped typo fix that must leave vendored code alone). Its baseline is `<model>.frontier.json`. A plain run that replaces an existing baseline first copies it to `.bak`. Each task line reports output cut-offs (`SessionStats::output_cutoffs`). The child process gets a closed stdin.

## Dependency rules

- **Primary crates:** ratatui + crossterm (TUI), tokio `current_thread` (runtime), reqwest with rustls (HTTP), clap derive (CLI), thiserror (lib errors) + anyhow (bin), serde + serde_json (JSON), toml (config), tracing + tracing-subscriber `json` (logging), jsonrpsee feature-gated (RPC). Git operations (snapshots, sub-agent worktrees) run the `git` CLI as a child process; no git library is linked. The only exception is the TUI's branch label (`src/ui/project.rs`), which reads `.git/HEAD` as a plain file because it polls every 2 s.
- **Diff crate (M40):** `similar` (3.x, default features: text diffing only, pure Rust, no dependencies) builds the unified diffs behind `edit`/`write`/`delete` previews in `src/tool/diff.rs`. It is used only there; the TUI parses the resulting unified text and never depends on it.
- **No C dependencies** in the primary tree: avoid git2, openssl, rapidjson, zstd-sys and aws-lc. Build with `--target x86_64-unknown-linux-musl` for full static.
- **Enforcement:** `deny.toml` is checked by `cargo deny check` in CI. It bans the C crates above, allows only AGPL-compatible licences and crates.io sources, and fails on RustSec advisories (the advisories job reports without blocking, since new advisories arrive without a code change). Duplicate versions warn; the known ones are listed in its `skip` table with the upstream crate holding each back, so remove an entry when that upstream moves.
- **TLS (reqwest 0.13, `rustls-no-provider`):** never enable reqwest's `rustls` feature, which pulls in aws-lc-rs (C). `model::http::ensure_crypto_provider` installs *ring* as the process-wide rustls provider (called first in `main` and by every client constructor); building a reqwest client without it panics. All okeanos clients come from `model::http::client_builder`: certificates are verified by `rustls-platform-verifier` (the OS verifier on Windows and macOS), and on Linux and other non-Apple Unix systems Mozilla's roots (`webpki-root-certs`) are merged with the system store so hosts without a CA bundle still work. rmcp builds its own clients (keeping its same-origin redirect policy) on the same reqwest and provider.
- **Randomness:** `getrandom` (already compiled through `uuid`) supplies retry jitter and session-id entropy; `rand` is not a direct dependency.
- **Time:** `jiff` (pure Rust, also used by rmcp) for timestamps: the model-cache file (RFC 3339, readable from caches written by the earlier chrono code), session listings and log-tail clock. Not `chrono`, which RustSec lists as unmaintained; it still enters with the `mcp` feature through rmcp, oauth2 and schemars.
- **Session compression crates:** `flate2` (default pure-Rust `miniz_oxide` backend) writes gzip segments and frames clipboard PNGs. There is no zstd crate: no shipped version ever compressed a rotated segment, so there are no `.zst` logs to read.
- **Platform process-control crates (M29):** `nix` (`signal`, `process`; Unix-only target dependency) for process-group signalling and starting `run` children in a new session and `windows-sys` (Windows-only target dependency, features `Win32_Foundation`/`Security`/`Storage_FileSystem`/`System_Diagnostics_ToolHelp`/`System_IO`/`System_JobObjects`/`System_Threading`) for Job Objects, resuming suspended children and handle final paths. Both are raw-binding crates with no C code; neither is compiled on the other platform. tokio additionally enables `io-util` and `sync`.
- **TUI input crates (`tui` feature):** `arboard` (`default-features = false`, `features = ["image-data"]`) for text and image clipboard access in the input composer, `base64` (0.23, pure Rust) for `ImagePart` encoding (PNG framing uses the primary `flate2` crate), and `unicode-width` (0.2, the version ratatui 0.30 uses) to map mouse columns to text columns. ratatui is built with `default-features = false` and `crossterm_0_29`, `layout-cache` and `underline-color`, so its crossterm backend shares the direct `crossterm` 0.29 dependency. `arboard` is pure Rust on all targets (Win32 via `clipboard-win`, `objc2` on macOS, `x11rb` on Linux; no Wayland feature), so musl static builds stay C-free. All are used only from `src/ui/`.
- **Feature flags:** `tui`, `config-file` and `markdown` (default; `tui` also enables `toml` for theme files, and the `okeanos` binary requires `config-file`); `rpc` (jsonrpsee HTTP/WebSocket server only), `mcp` (MCP client), `otel` (OTLP export), `markdown` (pulldown-cmark without its CLI/HTML defaults + syntect with bundled syntaxes/themes and the pure-Rust `fancy-regex` engine, with process-wide cached syntax/theme definitions). Builds without `markdown` retain literal assistant text. The `MockModel` is always compiled: the binary uses it for `OKEANOS_REPLAY_SESSION` and as the fallback when no provider is configured.
- **Config crate rule:** `toml` is added only for config parsing; it sits in the CLI/config layer, never in the harness `lib`.
- **Layering rule:** `src/lib` (harness) depends only on model/tool/perm/context/session/snapshot/events — never on `ui`, `headless`, or `cli`. UI and headless depend on the harness, not vice versa. Sub-agent delegation (`src/harness/subagent.rs`) is part of the harness lib; it uses `ReactLoop`, `ToolRegistry`, `Policy`, `CostTracker`, `Conversation`, `SnapshotStore` — all harness-internal.
- **No circular dependencies** between subsystems.

## Background git fetch

The interactive shell owns the pending consent offer and its dialog state.
`git::should_prompt` checks repository membership and the optional preference;
an absent config section is treated as unset. Choices are persisted through
`Config::save_git_auto_fetch` before an accepted offer starts the worker.
Dialog behavior and input priority are specified in [the TUI design](design/tui-design.md).

When okeanos runs inside a git repository, `[git] auto_fetch` can start a
background task that runs `git fetch` from each configured remote on a
refresh interval (default 5 minutes). Fetches are best-effort: failures are
logged at debug level and never surface to the user, and no network happens at
all when `auto_fetch` is disabled or the host is offline. The `git` CLI is used
(as a child process), keeping the tree pure-Rust and musl-friendly. This keeps
remote-tracking refs current so the branch label in the TUI and any
remote-aware tooling stays up to date during a session.

## Distribution

The npm package is a dependency-free Node.js launcher plus version-pinned optional platform packages; it does not change the Rust binary or its dependency tree. npm installs only the package matching the host OS and architecture, with no install script. `npm/cli.js` inherits streams, forwards arguments and termination, and mirrors the native exit status. The release workflow checks that Cargo, npm and tag versions agree, publishes the GitHub Release, then packages the same build artifacts for npm. Platform packages publish before the main package using the `NPM_TOKEN` Actions secret; retries skip an already-published version only if its package integrity matches.

## Testing strategy

| Layer | Tooling | Scope |
|-------|---------|-------|
| Unit | `cargo test`, mock provider | ReAct loop, approval policy, context cap, tool execution, snapshot undo/redo, config load + secret substitution, token counter, model capability negotiation, text tool parsing, tier selection, edit format validation, tool execution interrupt/cancel, M46 context breakdown and per-tier prompt/schema budgets, **agent profile parsing, sub-agent spawn validation, tool subset selection, token budget child accounting, depth enforcement, approval bubbling routing** — no network |
| Integration | in-crate tests with the mock provider | CLI modes, headless JSON event parity with TUI events, session log append, snapshot round-trip, `--resume` restore, graceful shutdown flush, small-model text-based tool calling, interruptible tool execution, cost cap enforcement, **sub-agent delegation end-to-end: spawn, progress events, approval bubbling, completion, result aggregation, workspace modes (inherit/branch)** |
| TUI snapshot | golden buffer files | Rendered frame at 80×24 and 120×40; resize reflow; modal re-center; **FleetView panel with active sub-agents** |
| Visual audit | automated contrast check | WCAG AA/AAA ratios per tui-design.md §2 on both canvases |
| Reduced motion | config toggle | No time-dependent frame changes when disabled |
| Event parity | harness test harness | Every TUI state transition has a matching JSON event (tui-design.md §7), **including SubAgentProgress, SubAgentComplete, bubbled ApprovalRequest** |
| Clippy/fmt | CI | `cargo clippy -- -D warnings`, `cargo fmt --check` |

## Scalability considerations

- **Context:** Hard cap with a clear error, plus optional compaction (`src/context/`, behind the `ContextCap` seam). Selective file inclusion and history-turn capping are tier-aware (small models get fewer files and turns).
- **Concurrency:** Single-threaded tokio `current_thread` for the ReAct loop. Parallel tool execution can be added later behind the `ToolRegistry` without changing the loop signature. **Sub-agents run as independent background tasks; each has its own `ReactLoop` on the same runtime. Concurrency bounded by global spawn budget (default 64) and per-session token budget.**
- **Providers:** New providers implement `Model` + declare `ModelCapabilities`; no changes to harness logic. Provider selection is config-driven (feature flags at build time, env/CLI at runtime). Local/self-hosted models require explicit TOML capability override. **Per-agent model override enables cost-optimized routing (Haiku for exploration, Opus for reasoning).**
- **Tools:** New tools implement `Tool` and register in the registry. Tool subset is selected by model tier; small models get a minimal subset. No harness changes. **Sub-agent tool subset is a further filter of the tier subset via profile allowlist/denylist.**
- **Transport:** stdio JSON-RPC first; HTTP/WebSocket via `jsonrpsee` behind the `rpc` feature. Adding a transport means implementing `HeadlessDriver`, not touching the loop.
- **Session log:** Append-only JSONL with optional rotation/compression (`src/session/`), which doesn't affect the loop. Rotation renames the active `session-{id}.jsonl` to the next free index (`.1.jsonl`, `.2.jsonl`, …; never onto an existing segment), and resume replays rotated segments by index, then the active one. The background worker compresses every rotated segment as gzip (`.jsonl.gz`) on its next pass, then prunes rotated segments beyond `keep_rotated_segments` or older than `max_age_days`; `rotation.compression = "zstd"`, `zstd_level` and `zstd_long_distance_matching` are deprecated, accepted with a startup warning, and write gzip. A stray `.jsonl.zst` segment makes resume fail with an error that says how to decompress it, rather than silently dropping history. **Sub-agent events are tagged with `subagent_id` in the parent's log for traceability.**
- **Workspace isolation:** `branch` mode creates git worktrees via the `git` CLI; cleanup on sub-agent completion. Number of concurrent worktrees bounded by spawn budget. No persistent disk growth.

## Tooling, skills and extensibility

- **Tool order** is deterministic (BTreeMap) for prompt-cache stability; per-tier sets come from `tool::builtin_registry`.
- **read** is line-numbered with offset/limit; **grep** uses the ignore crate (gitignore, glob filter, context); **glob** finds files; **edit** is available on every tier.
- **MCP**: parallel connect, per-call `timeout_secs`, one reconnect, stderr drained, spec cache (DeferCached), tool deferral behind `tool_search` when more than `defer_tools_over` tools exist, project `.mcp.json`. Unannotated MCP tools require approval (Network). Streamable HTTP runs over rustls/ring (pure Rust).
- **MCP OAuth (M35)**: Streamable HTTP servers without `bearer_token` use rmcp's `auth` flow (`src/tool/mcp/oauth.rs`). `okeanos mcp login <server>` discovers the authorization server (RFC 9728/8414), registers a client (pre-registered, CIMD or dynamic registration; PKCE), opens the browser and receives the redirect on a one-shot `127.0.0.1` listener (5 min timeout). Tokens and the client id live in a per-server JSON file `<data_dir>/okeanos/mcp-auth/<name>-<hash(url)>.json`, written atomically with mode `0600` on Unix, never in config, logs or the session log. On connect the stored credentials are loaded; rmcp refreshes the access token transparently and the refreshed token is re-saved. A rejected/expired grant surfaces as "run `okeanos mcp login <server>`". `okeanos mcp logout <server>` deletes the file. A static `bearer_token` takes precedence. Adds only pure-Rust crates (`oauth2` via rmcp `auth`; the shared `reqwest` names the client type); no C dependencies.
- **Multimodal MCP results (M34)**: `render_result` keeps text + placeholders and returns accepted image blocks in `ToolExecutionResult.images`; the ReAct loop attaches them to the tool message (`MessageExtras.images`) only if `ModelCapabilities.vision` is true (catalog `vision`, override `[model.capabilities] vision`; default false). Adapters: Anthropic puts image blocks inside `tool_result`; OpenAI Responses uses `input_image` in `function_call_output`; OpenAI Chat and Google append images as a user message/part after the tool results. Pruned tool results drop their images.
- **Built-in MCP servers**: `context7` (library docs, `https://mcp.context7.com/mcp`) and `gh_grep` (GitHub code search, `https://mcp.grep.app`) are connected by default as read-only Streamable HTTP servers (no login, no approval prompts, 8s connect budget, `DeferCached` startup unless `[mcp] startup_policy` is set; tools are deferred behind `tool_search`). Failures are non-fatal (offline works). Query text is sent to those third-party services: disable all with `[mcp] builtin_servers = false` or one via `[[mcp.servers]] name = "gh_grep" enabled = false`. `read_only = true` on any server downgrades its tools to the Read category.
- **Web fetch (M50)**: `web_fetch` is a Network-category built-in for mid/frontier tiers. Host-scoped permission rules (`web_fetch:docs.rs`) govern redirects as well as the initial tool call; every redirect is denied unless policy returns `Allow`. Manual redirects, DNS pinning, private/special-address checks, disabled proxy environment, request/response caps and the untrusted-content wrapper are implemented in `src/tool/builtin/web_fetch.rs`. Uses `reqwest`; no new dependency is added.
- **Skills**: <root>/<name>/SKILL.md with frontmatter; only a name/description index is in the system prompt and the skill tool loads bodies. Roots: configured dir, .okeanos/, .claude/, .agents/ skills (project, then home).
- **Hooks and checks**: [[hooks]] events `PreToolUse`, `PostToolUse`, `UserPromptSubmit`, `Stop`, `SessionStart`, `SubagentStop` (regex matcher, command, `fail_closed`). Matching hooks run concurrently. Exit 2 blocks (stderr is the reason); stdout may be JSON `{"decision":"allow|ask|deny","reason","updated_input","additional_context"}` (block > ask > allow; `updated_input` rewrites tool args before the policy check) or plain text added as context. M49 `[[checks]]` are a narrower stop-time front end: they run only after successful file changes and route every process through the `run` policy and sandbox boundary. Stop hook/check feedback makes the model continue for at most 3 rounds. Tool hooks run for parallel read batches and sub-agents too.
- **Permissions**: `harness::gate::evaluate` is the single path (PreToolUse hooks, then `Policy`) used by serial, parallel and sub-agent calls. A call refused by policy or by the user is not asked about again in the same turn: the model gets the refusal back at once, and a third refusal of the identical call (`REFUSAL_STOP`) stops the loop. `[permissions]` `deny`/`ask`/`allow` rules (`tool[:pattern]`, deny > ask > allow); `run` commands are normalized past global flags (`git -C x push` is `git push`); unparseable ones can't be session-granted. Modes: default, accept-edits, plan, yolo (`--permission-mode`, Shift+Tab). Sub-agents inherit deny/ask rules and the mode. `read`/`grep` and `@path` prompt attachments skip credential files unless `protect_secrets = false`; `run` path-checks common mutating programs against the write roots. Windows has no OS sandbox backend (`okeanos doctor` reports it).
- **Project trust**: `okeanos.toml`, `.mcp.json` and `.okeanos/agents/*.toml` are trusted per directory by content fingerprint (`okeanos trust [--revoke]`, `OKEANOS_TRUST_PROJECT=1`, prompt on first interactive run). Untrusted projects only contribute a restrictive overlay (context/cost/ui/snapshots/compaction/tool_cache, model basics, `deny`/`ask`, plan mode, a sandbox); hooks, checks, MCP, providers, agents and allow rules are ignored.
- **ACP**: okeanos::acp provides the JSON-RPC/event translation layer; run it with `okeanos --acp` (stdio, newline-delimited JSON-RPC; supports session/new, session/prompt, session/cancel and session/request_permission).
