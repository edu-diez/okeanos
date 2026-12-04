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
| **Tool execution** (`src/tool/execute/`) | Interruptible local process execution; default timeout; merged ordered output with bounded head/tail capture; process-tree kill (Unix process group / Windows Job Object); exit-based completion with bounded drain; scrubbed environment; closed stdin; head/tail output truncation counted vs cap. Currently implemented in `src/tool/builtin/run.rs`. Incremental output (M31): `Tool::execute_streaming(args, ToolOutputSink)` (default delegates to `execute`); the ReAct loop forwards sink chunks as ephemeral `ToolOutput` events (not session-logged, capped per call). | `ToolExecutor`, `ProcessHandle`, `StreamBuffer` |
| **Workspace confinement** (`src/tool/workspace.rs`) | Process-wide writable roots (project root + `permissions.extra_write_roots`); canonicalizes through symlinks, rejects `..` escapes, protects `.git` and `.env*`; checked by `write`/`edit`/`delete` before any mutation (M29). | `set_roots`, `guard_write` |
| **File IO** (`src/tool/builtin/fsio.rs`) | `write`/`edit` write atomically (temp file + fsync + rename, symlinks written through), run blocking IO off the async executor, preserve BOM/uniform CRLF, refuse non-UTF-8 files and files over 20 MiB, and reject modifying a file that changed since the model last `read` it (content-hash stamp). | `atomic_write`, `check_unchanged` |
| **Provider HTTP** (`src/model/http.rs`) | One client builder with a 30 s connect timeout and a 120 s per-read idle timeout (`OKEANOS_HTTP_CONNECT_TIMEOUT_SECS` / `OKEANOS_HTTP_READ_TIMEOUT_SECS`); a stalled stream surfaces as a retryable `StreamInterrupted`. | `provider_client` |
| **Background jobs** (`src/tool/builtin/jobs.rs`) | M32. `run` with `background: true` spawns through the same guard/sandbox/env-scrubbing path and returns a job id; a supervisor task per job keeps a bounded output tail. `job_output` (Read) polls new output/status, `job_kill` (Process, approval-gated) stops the tree. Max 8 running jobs; jobs die with the runtime. Mid/Frontier tiers only. | `JobManager`, `JobOutputTool`, `JobKillTool` |
| **Questions** (`src/tool/ask.rs`, `src/harness/react/ask.rs`) | M42. The read-only `ask` tool (mid/frontier tiers, registered by `tool::builtin_registry`) declares its schema in `tool/ask.rs`; `ReactLoop` intercepts the call (like `agent`/`exit_plan`), validates it, emits a `Question` event and waits on its answer receiver (`with_answer_receiver`) until the matching `Answer` arrives or the turn is interrupted (then `cancelled`). No receiver means `unavailable`. No timeout in the loop: headless `prompt` applies `--approval-timeout-sec` itself. Sub-agent questions carry the `<subagent_id>/` id prefix and the parent's answer router (`ensure_answer_router`, same design as the approval router) delivers the answer to the right child. | `AskTool`, `Question`, `Answer`, `AnswerRoutes` |
| **Steering** (`src/harness/steering.rs`, `src/harness/react/steer.rs`) | M45. Messages the user sends to a running turn. `SteerInbox` is a small shared, bounded (5) inbox that accepts messages only while a turn runs (`ReactLoop` opens it at turn start and closes it at the end); the TUI composer and the RPC `steer` method are its senders. `ReactLoop::with_steering` makes the top-level loop read it in `prepare_iteration`, between iterations only, so a message is never inserted between a tool call and its result. Each message goes through the prompt hooks and `@file` expansion, is added with `Conversation::add_steering_message` (counts against the cap, one compaction tried) and announced as a session-logged `message` event with `extras.steered`. Sub-agents get no inbox. | `SteerInbox`, `SteerError`, `SteerParams` |
| **OS sandbox** (`src/tool/sandbox.rs`) | Optional (M30), independent of approvals. `permissions.sandbox = none \| read-only \| workspace-write` (default `none`), `permissions.sandbox_network` (default `false`). `Sandbox` trait rewrites the `run` command line to spawn through an external helper — Linux: `bwrap`; macOS: `sandbox-exec` (Seatbelt); Windows: unsupported, so an enabled sandbox fails closed. Nothing is linked (no C deps; musl-safe). | `Sandbox`, `SandboxMode`, `SandboxPolicy`, `set_policy` |
| **Edit format** (`src/tool/edit/`) | Diff/patch default for frontier; whole-file/str_replace fallback for small models; per-model edit-format hint; preflight-validate patches before applying; never silently truncate or partially apply. | `EditFormat`, `PatchValidator`, `PatchApplier` |
| **Cost budget** (`src/cost/`) | `CostTracker` is always created (`wiring::build_cost_tracker`) so the status bar shows an estimate with no configuration; it prices provider-reported usage once per model call. Limits are opt-in: hard session cost cap (USD) and per-turn soft warning threshold; cache-aware input pricing from the model catalog or user per-model config; missing cache rates fall back to plain input pricing with a warning; an unpriced model logs one warning and estimates $0. | `CostBudget`, `CostTracker` |
| **Conversation & context** (`src/context/`) | Message history, tiered system prompt + `skills/` concatenation, hard context cap, context-cap error, approximate token counting, cost estimation, selective file inclusion, history-turn capping per tier, context window warnings before cap, and M46's live next-request breakdown (`/context`, RPC `context`) from the assembled prompt, history and tool specs. | `Conversation`, `ContextCap`, `TokenCounter`, `ContextBreakdown`, `CostEstimate`, `Tier`, `SelectiveContext`, `ContextWarnings` |
| **Durable memory** (`src/context/memory.rs`, `src/tool/builtin/remember.rs`) | Cross-session context (M28): hierarchical `AGENTS.md`/`CLAUDE.md` instruction loading (user dir → project root → CWD), size-capped with explicit truncation notices; file-based memory store (`MEMORY.md` index + topic files, project and user scope) with the index injected into the system prompt; `remember` tool writes through the permission layer. All loading happens once at startup, synchronously, from a handful of small files; no embeddings, no index service. | `MemoryConfig`, `InstructionFile`, `MemoryIndex`, `ProjectContext`, `RememberTool` |
| **Session resume** (`src/session/`) | Append-only JSONL log, session header (id, cwd, version), resume by session ID, project-scoped session directory, corrupted-line tolerance. | `SessionLog`, `SessionHeader`, `ResumeStore` |
| **Session log** (`src/session/`) | Append-only JSONL log of messages, tool calls, results, approvals, snapshot events; session header with id/cwd/version; resume by session ID; project-scoped storage. | `SessionLog`, `SessionHeader`, `ResumeStore` |
| **Git snapshots** (`src/snapshot/`) | gix-based git snapshots before destructive actions and on `/undo`/`/redo` boundaries; snapshot store. | `SnapshotStore`, `UndoRedo` |
| **Sub-agent delegation** (`src/harness/subagent.rs`, `src/tool/agent.rs`) | Dedicated `agent` / `wait_agent` / `exit_plan` tools (schemas in `src/tool/agent.rs`, handled by `ReactLoop`); `todo.delegate` kept as a background-spawn alias. Built-in `explore`/`plan`/`general` profiles (overridable via user/project profiles). Per-sub-agent ReAct loop with isolated context, tool subset, real model resolution, turn/token limits, depth limit; concurrency cap (4); approval routing by `<subagent_id>/` id prefix; worktree cleanup (changed `branch` worktrees are committed to `okeanos/<id>` first); foreground results returned as the tool result, background results delivered as `<subagent-result>` user messages and awaited before a turn completes; child spend charged to the parent's `CostTracker`. | `SubAgent`, `AgentProfile`, `AgentRegistry`, `SubAgentHandle`, `SubAgentProgress`, `SubAgentComplete`, `WorkspaceHandle` |
| **TUI** (`src/ui/`) | Terminal rendering per tui-design.md; ratatui + crossterm; themes from `assets/themes/`. | `TerminalApp`, `Theme`, components (conversation, modal, status bar, FleetView, …) |
| **Headless/RPC** (`src/headless.rs`) | JSON event emitter shared with TUI; stdio or JSON-RPC transport; identical event stream to TUI (tui-design.md §7). | `HeadlessDriver`, `JsonRpcServer` (feature-gated) |
| **Logging** | `tracing` spans/events; JSON subscriber via tracing-subscriber; `RUST_LOG` filtering. | — |

## Ownership boundaries

- **Harness owns:** ReAct loop state, context cap, retry policy, dispatch to tools/models, approval gating. It is the single source of truth for task progress.
- **Model owns:** Provider-specific request/response shaping, auth headers, SSE stream parsing, capability negotiation, text-based tool output parsing. The harness never touches provider internals directly.
- **Model capabilities own:** Declared per-model capabilities (tool_calling, structured_output, thinking, max_context, max_output, temperature_supported). Explicit TOML override for local/self-hosted models; fail closed on missing required capability.
- **Text tool parsing owns:** Parsing raw model output into tool invocations for models without native function calling; lenient repair of common quote/bracket errors.
- **Selective context owns:** Choosing which files to include based on task relevance (symbol scanning via ripgrep, pure Rust); capping history turns per model tier.
- **Edit format owns:** Diff/patch vs whole-file decision per model tier; preflight validation of patches before applying; never silently truncates or partially applies.
- **Tool execution owns:** Streaming output capture, timeout enforcement, cancellation signal handling (SIGTERM→grace→SIGKILL), drain-after-exit; no tool execution blocks the ReAct loop indefinitely.
- **Cost budget owns:** Session cost cap enforcement (USD), per-turn soft warnings, fail-closed on unknown pricing; refuses new tool calls exceeding cap, lets in-flight work finish.
- **Tool owns:** Its own JSON schema, argument validation, execution, and result shaping. The permission layer wraps tool execution; tools do not bypass it.
- **Permission layer owns:** The allow-list and approval decisions. No tool executes a write/delete/network operation without policy approval.
- **Session log owns:** Append-only durability. It is write-only after creation; snapshots reference log positions.
- **Snapshot store owns:** Git object writes via gix; undo/redo cursor. It never mutates the working tree outside policy-approved operations.
- **Sub-agent delegation owns:** Agent profile registry (project + user config), sub-agent spawning lifecycle, per-sub-agent `ReactLoop` instances, tool subset selection, token budget child accounting, delegation depth enforcement, workspace isolation (git worktree for `branch` mode via gix), approval routing between parent and sub-agent event channels. The parent harness owns the delegation decision; each sub-agent owns its own loop execution.
- **TUI owns:** Rendering and **input loop for interactive mode**. In interactive mode, the TUI owns the input composer; user input triggers a single ReAct turn via the harness, then control returns to the TUI. The TUI does not run an autonomous loop — it drives the harness turn-by-turn. In headless/RPC mode, the harness runs the full ReAct loop autonomously. FleetView panel renders sub-agent status and provides steer/stop controls.
- **Headless/RPC owns:** Transport serialization (JSON over stdout/stdio/HTTP). Same event structs as the TUI renderer.

## Public vs private state

**Public (cross-subsystem, serialized):**
- `Message` (role, content, tool_calls, tool_call_id, ts)
- `ToolCall` / `ToolResult` (id, name, args, output, ok, duration_ms, truncated)
- `ApprovalRequest` / `Approval` (id, tool, args, decision)
- `Question` / `Answer` (id, question, options, allow_free_text / status, answer, option) — the `ask` tool's pause/resume pair, mirroring approvals
- `Todo` (id, title, done)
- `Status` (model, tokens_in, cache_read_tokens, tokens_out, cost, elapsed, retries, mode)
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
| Exit | Ctrl+D / `/quit` | Task complete / error / SIGINT |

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
    │       ├── WorkspaceHandle: inherit | branch (gix worktree) | share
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
- **Shutdown boundary:** Signal handler owns SIGINT/SIGTERM; it flushes the session log, drains the ReAct loop, teardowns the TUI, then exits. No subsystem may block shutdown indefinitely.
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
│   │   ├── react/         # mod.rs loop+config; dispatch, parallel, authorize, budget, compaction_glue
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
│   │   ├── catalog.rs     # models.dev-derived catalog: bundled assets/models.json + 24h user cache (context, output, vision, reasoning, input/output/cache prices; tier derived from capabilities)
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
│   │   └── resume.rs      # --resume <id>, project-scoped storage
│   ├── snapshot/
│   │   ├── mod.rs
│   │   ├── store.rs       # gix-based snapshot store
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

## Planned harness maintenance (M51–M52)

This section is an implementation map for future work, not a description of shipped behavior. Scope, acceptance tests and release rules are in [roadmap.md](roadmap.md#planned-smaller-change-contexts-and-correct-acp-workspace-scope-m51m52). The two changes are independent.

### M51: smaller, concern-oriented ReAct modules

Keep `ReactLoop` as the single owner of agent progress, with inherent implementations in private child modules. Preserve public paths by re-exporting moved types from `harness::react`; do not introduce new traits, a service locator or a parallel state machine. Proposed destinations below may be combined where splitting would force every change to read several tightly coupled files.

| Change concern | Current entry points in `src/harness/react/mod.rs` | Proposed home under `src/harness/react/` |
|---|---|---|
| Public loop types | `ReactError`, `LoopDecision`, `FallbackConfig`, `ReactConfig` | `error.rs` and `config.rs`; keep `LoopDecision` in `mod.rs` unless moving it helps |
| Construction and configuration | `new`, `with_*`, accessors, `set_model` | `setup.rs`; keep the `ReactLoop` declaration and module/navigation map in `mod.rs` |
| Turn orchestration | `run`, `run_inner`, `run_turn*`, `prepare_iteration`, `iterate`, completion decisions and interrupt handling | Keep in `mod.rs` so the control flow remains directly readable |
| Prompt/request assembly | `expand_prompt`, `build_search_terms`, `build_model_messages`, `build_simpler_model_messages`, `goal_reminder`, tool overhead and context-breakdown helpers | `prompt.rs`; existing `steer.rs` and `compaction_glue.rs` retain their own lifecycle logic |
| Provider calls and streaming | `call_model`, `recover_from_model_error`, `emit_failed_call`, `CallTiming` | `model_call.rs`; preserve distinction between provider retries and tool recovery in existing `recovery.rs` |
| Text-tool adaptation | `execute_text_tool_calls*`, `parse_and_run_text_tool_calls` | `text_tools.rs`; continue through existing `dispatch.rs` validation/execution, not a second execution path |
| Events and persistence | `emit_*`, sub-agent completion logging, `add_tool_result_message`, snapshot/undo/redo helpers | `recording.rs`; keep event emission and session-log ordering together |
| Prompt/stop hooks | `begin_prompt`, `stop_hook_feedback` | Keep with turn orchestration initially; existing `checks.rs` stays the stop-check implementation |
| Behavioral tests | Inline `mod tests` and mock-tool helpers | Private `tests/` modules by concern (turns, model calls, tools, recording); one shared helper module for genuinely reused fixtures |

Move implementation and its tests together; do not merely move all tests into one large file and call the split complete. Keep helpers private or `pub(super)` as needed, without widening the crate's public API. Update this table to the actual paths after extraction, and put a short concern-to-module index in `react/mod.rs` so an implementation agent can select a read set without opening the whole directory.

State lifetimes need a separate, explicit pass within this refactor. Identify which fields reset for a new prompt versus an iteration, survive across turns, or are shared with child agents before grouping any fields. Candidates such as `iteration`, `retries`, `start_time`, `stall`, `recovery` and `last_call` must retain their current reset points, not be reset wholesale just because they fit a `TurnState` struct. Conversation, cumulative usage/cost, session services and approval/answer routing remain session-owned. A private state grouping is useful only if it reduces the change surface without borrow gymnastics or forwarding boilerplate; mechanical module extraction does not require it.

The optimization target is the source and tests read to make a change, not the number of Rust files. Measure representative read sets before and after, including shared types/helpers. Smaller files do not automatically save tokens when a task still needs every file, and this work changes neither runtime prompts nor M46's prompt/schema budgets.

### M52: session-scoped workspace execution

Current code map:

| Concern | Implementation to inspect/change |
|---|---|
| Launch-time global settings | `src/modes/mod.rs::run_with_prompt` installs writable roots and sandbox settings once |
| ACP session construction and concurrency | `src/modes/acp.rs::acp_new_session`, `run_acp` (multiple live sessions, separate prompt tasks) |
| Loop root metadata | `ReactLoop::with_project_root` currently stores the root; it does not itself configure tools or their guards |
| Tool creation | `src/tool/mod.rs::builtin_registry`, with concrete tools in `src/tool/builtin/` |
| File confinement | `src/tool/workspace.rs::{set_roots, guard_write, guard_read}` and write/edit/delete callers; inspect read/search relative-path handling too |
| Process confinement and CWD | `src/tool/builtin/run.rs::{RunTool::with_working_dir, spawn_piped_in_dir}`, `src/tool/sandbox.rs::{set_policy, apply}` |
| Background process lifetime | `src/tool/builtin/jobs.rs` must capture the originating session's execution scope rather than consult another session's settings later |
| Inherited/isolated workspaces | `src/harness/subagent.rs` tool construction and workspace selection; preserve inherit/share/branch behavior |
| Related process-wide inputs | `src/harness/exec_policy.rs` and `src/tool/run_env.rs`; trace consumers so session wiring does not accidentally select another session's policy |

The intended seam is a small explicit workspace execution scope (canonical base directory, writable roots and sandbox settings) owned by a session and passed to the tools that need it. Resolve relative file paths against that base and set child-process CWD directly; never use `std::env::set_current_dir` or swap global roots around an async turn. Do not union all live sessions' roots: that would silently broaden each session's write access. Registry construction must retain `tool::builtin_registry` as the sole tier-selection authority.

Capture the scope for foreground and background execution, including sandbox wrapping and guard checks. Reject an invalid session directory or required root instead of silently turning an empty canonicalized root set into unconfined access. Preserve extra-write-root handling, protected-path checks, approvals, cancellation and output bounds. Rebind child workspace roots deliberately when constructing branch/share tools; do not blindly copy a parent's absolute base directory.

Keep the first fix focused on execution scope. Configuration still has the documented global/project layering: this plan does not silently introduce per-session project-config reloads or authorize configuration from a different directory. During implementation, make that startup-config behavior explicit and track any desired per-session trust/config loading separately.

Start with an ACP integration test using a mock provider and real local tools; the existing outside-root unit test establishes only the guard's behavior, not end-to-end ACP correctness. The roadmap defines the regression cases. A temporary global-root update in `acp_new_session` is not a valid fix because sessions can remain live concurrently.

## Planned: reasoning levels (M53)

Implementation map, not shipped behaviour. Requirement: FR-83 in [product-spec.md](design/product-spec.md); scope in [roadmap.md](roadmap.md#planned-per-model-reasoning-levels-m53).

| Concern | Where |
|---|---|
| Level type and `GenerationParams.reasoning` | `src/model/model_trait.rs` (`ReasoningLevel` becomes an opaque string newtype; `effort()`/`budget_tokens()` move into the adapters that need them) |
| Per-model level list | `ModelCapabilities` gains `reasoning_levels: Vec<String>`; filled by `Config::model_capabilities` with the existing layering (tier defaults < bundled table < `[models."<id>"]`); bundled table next to `assets/models.json` |
| Config | `ModelOverride.reasoning_levels`, `ProviderSection.reasoning_levels` and `reasoning_body` (a `toml::Value` validated at load: `{level}` is the only placeholder) |
| Request shaping | each adapter in `src/model/` maps the level to its native field; `openai.rs` (`kind = "openai-compatible"`) renders the template, defaulting to top-level `reasoning_effort`, or `reasoning: {effort}` for OpenRouter's base URL |
| Validation | `wiring::apply_cli_overrides` checks `[model] reasoning` and `--reasoning` against the list and returns an error naming the valid levels |
| Runtime change | `ReactLoop` owns the session level and applies it from the next call (like `set_model`); `/model` keeps it only if the new model lists it |
| UI/RPC | `/thinking` picker and status-bar suffix in `src/ui/`; `status.reasoning` in `src/events.rs`; `set_reasoning` in `src/modes/rpc.rs` and `rpc_ws.rs` |

The harness `lib` still never depends on `ui`, `headless` or `cli`, and no dependency is added. The template is data, not code: a gateway that changes its field needs a config edit only.

## Planned: capabilities from the model listing (M54)

Implementation map, not shipped behaviour. Requirement: FR-84 in [product-spec.md](design/product-spec.md); scope in [roadmap.md](roadmap.md#planned-capabilities-from-the-providers-model-listing-m54).

| Concern | Where |
|---|---|
| Listing with metadata | `src/model/list.rs`: `list_models` returns entries with optional metadata instead of bare ids; `parse_model_ids` keeps working on top of it so existing callers and tests stay valid |
| Per-provider parsers and the generic reader | `src/model/list.rs` (one parse function per `ProviderKind`, plus the field-alias reader and `listing_fields`); output reuses `CatalogEntry`, so `tier()` and pricing logic are shared |
| Listing cache | `src/model/catalog.rs` gains a sibling cache (same refresh/offline rules, one file per hashed base URL); no keys stored |
| Layering | `Config::build_capabilities_base` in `src/config/mod.rs`: tier defaults < catalog < listing < `[model.capabilities]` < `[models."<id>"]`; `is_known_model` becomes a "capabilities resolvable" check that reports the missing field |
| Runtime switch | `switch_model` in `src/modes/interactive.rs` uses the same resolver instead of `is_known_model`; the picker (`src/ui/components/model_picker.rs`) drops non-chat entries |
| Prices | `ConfiguredPricingProvider` in `src/wiring.rs` looks up listing prices before catalog prices, keyed by provider and model |

The harness `lib` still never depends on `ui`, `headless` or `cli`, and no dependency is added. A gateway with unusual field names is handled by `listing_fields`, so it needs a config edit and no code. The listing is untrusted input: values are validated and clamped before they become capabilities.

## Security model

1. **Safe by default:** No write, delete, or network operation executes without policy approval. Read-only operations (read, grep, todo list) run without confirmation.
2. **Allow-list:** Commands (for `run`, as `run:<program>[ <subcommand>]` rules), hosts (for model provider), and tool names are checked against an allow-list; defaults deny. File mutations are confined to the workspace roots (see 12).
3. **Confirm-before:** write/delete/network require explicit allow (TUI modal or RPC approval). `allow-always` grants are session-scoped and recorded in the session log.
4. **Permission boundary for processes:** The `run` tool executes a program directly (no shell) inside the permission layer; its category is `Process` (M33, gated like `Network`). `allow-always` on `run` is scoped to the command and refused for risky commands (shells, interpreters, sudo, rm, curl/ssh, `git push`…). The child gets a closed stdin and a scrubbed environment (secret-looking variables removed), or — with `permissions.env_allowlist` — only a baseline plus the listed names. When the model runs `sh|bash|zsh|dash|ash|ksh -c "<script>"`, the script is split into simple commands (`&&`, `||`, `;`, `|`, `&`, newline; quote-aware): `deny`/`ask` rules match any segment, `allow` rules/grants require every segment to be allowed, and scripts that cannot be analysed (command substitution, subshells, redirections, variable command words, keywords) are never auto-allowed. Rules also come from `exec-policy.toml` files (`src/harness/exec_policy.rs`): user `$XDG_CONFIG_HOME/okeanos/exec-policy.toml` and project `.okeanos/exec-policy.toml` (part of the trust fingerprint; untrusted → `deny`/`ask` only). By default there is **no OS-level sandbox** — an approved command runs with the user's full privileges; enable one with `permissions.sandbox` (item 14).
5. **No secrets in logs:** `tracing` events must not log API keys, auth headers, or tool args containing secrets; args are redacted by default in log output.
6. **Git sandbox:** Snapshots are taken only inside the session's working directory; gix never runs arbitrary git commands outside policy.
7. **Static binary reduces supply-chain surface:** No libgit2/openssl FFI (gix + rustls), minimizing native dependencies.
8. **Sub-agent isolation:** Sub-agents inherit parent's permission mode but receive a tool subset per profile (allowlist/denylist). They cannot escalate privileges beyond their profile. `branch` workspace mode uses gix worktrees for filesystem isolation; `share` mode uses a shared directory with path-scoped access.
9. **Approval bubbling:** Sub-agent approval requests route to parent; parent's decision is the only authority. Sub-agent cannot bypass approval by spawning children (depth limit enforced at spawn). Questions bubble the same way (M42): a sub-agent's `ask` reaches the user through the parent's event stream, answers return by id prefix, and a sub-agent whose parent cannot receive answers has no `ask` tool. A question is not a permission: answering one never grants a tool call.
10. **Token budget accounting:** A sub-agent runs with its own `CostTracker` (no USD cap) bounded by the profile's turn/token limits; its real spend is added to the parent's tracker when it finishes, so the parent's session cap applies. Global spawn budget (default 64) and a concurrency cap (4) prevent resource exhaustion.
11. **Plan mode:** In plan mode (read-only) the model calls `exit_plan(plan)`; the plan is saved to `.okeanos/plans/` and shown for approval, and on approval the mode switches to accept-edits.
11. **Instruction files and memory are untrusted-ish input:** `AGENTS.md`/`CLAUDE.md` and memory files from a cloned repo enter the system prompt, like in other agents; they cannot widen permissions because every tool call still passes `Policy::check`. They are plain files, not a new config source: they carry prose for the model and never change okeanos settings. `remember` is Write-category (approval required), slugs file names, and refuses to write outside the memory directories. Memory is never loaded from outside `<project_root>/.okeanos/memory/` or the user config dir.
12. **Workspace confinement (M29):** `write`, `edit` and `delete` reject paths outside the project root and `permissions.extra_write_roots` (symlinks/`..` resolved first), and always protect `.git/**`, `.env`/`.env.*` and the roots themselves. Reads are unrestricted. This guards against model mistakes and path tricks; it is not a sandbox against an approved `run` command. The argument-aware `guard_run` check is best-effort only (shell redirects, interpreters and VCS commands can still write anywhere); only the OS sandbox (item 14) actually confines `run`, so enable it wherever a backend exists. Windows has no confinement backend yet (Job Objects only kill the process tree).
13. **Process containment (M29):** timeouts and cancellation kill the whole process tree (Unix process group; Windows Job Object via `windows-sys`, a pure-Rust bindings crate). Default timeout 120 s. Output capture is memory-bounded.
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

`model/catalog.rs` maps models.dev `cost.cache_read` and `cost.cache_write` into `ModelPricing`; `[models."<id>"]` user config can override input, output and cache rates for custom or catalogued models. `CostTracker` prices uncached input separately from the reported cache-read/write subsets. If a cache rate is absent, cached tokens use the plain input rate and a warning is logged; unknown base model pricing is fail-closed only when a session cap is set (otherwise it estimates $0 with one warning). Session spending and the once-per-turn warning use the resulting estimate. `ReactLoop` accumulates provider-reported cache reads and includes `cache_read_tokens` in the shared `Status`, so TUI and headless/RPC stay in parity.

### Large-file outlines (M48)

`read` accepts `outline: true` to list line-numbered declarations or Markdown headings without returning source bodies. `src/tool/builtin/outline.rs` uses lazily compiled, line-based Rust regex patterns for Rust, Python, JavaScript/TypeScript, Go, Java, Kotlin, C#, C/C++ and Markdown; it adds no dependency or native code. The option reuses `read`'s secret-file guard, 20 MiB file limit, read-result TTL cache and write invalidation, and applies the standard head/tail output cap. Unknown file types and non-UTF-8 files return clear errors. Since this extends the existing `read` schema rather than adding a tool, it is available to every tier, including small; the M46 schema budget test records the measured increase.

### Web fetch (M50)

`web_fetch` is registered only for mid/frontier tiers and uses the existing `reqwest` rustls dependency. It parses HTTP(S) URLs, resolves and pins addresses to prevent DNS rebinding, disables environment proxies, manually follows at most five redirects, and re-checks each destination with the configured policy. Non-global addresses and known metadata hostnames are rejected unless the corresponding host is explicitly allowed. A total timeout and 1 MiB streamed-body limit bound requests; only HTML, text, JSON and XML are accepted. HTML is converted to readable text in the in-tree pure-Rust renderer. Results are marked as untrusted web content and use the standard tool-result byte cap; no cache, UI, RPC or event additions are needed.
## Weak-model support (M38)

- **Tier source of truth:** `tool::builtin_registry(tier, …)` decides tools; `context::tier::TierConfig` only carries generation params, selective-context limits, thinking replay and the per-tier tool output cap. Prompts under `assets/prompts/` are style/rules only (no tool lists).
- **Edit forgiveness:** `tool/builtin/edit.rs` — exact match → whitespace-insensitive line match (unique only) → closest-region hint on failure.
- **Argument checking:** `harness/react/dispatch.rs` validates args against the tool schema before execute (`tool::schema_check`), producing field-level errors with an example call.
- **Verification:** `harness/react/verify.rs` runs `[verify].command` after successful write/edit and appends a bounded summary.
- **Stall detection:** `harness/react/dispatch.rs` keeps a short window of call signatures + failure classes (oscillation, repeated failure) on top of the identical-call check.
- **Goal pin:** `harness/react/mod.rs` appends a transient reminder message to the request (not persisted) for the small tier.
- **Compaction scaling:** `CompactionConfig::scaled_for_window(window)` clamps token budgets to window fractions.

## Weak-model support, part 2 (M39)

- **Verified retry (M39a):** `[verify] on_fail = "retry"`, `retry_after`, `max_rollbacks`. `harness/react/recovery.rs` records the files `write`/`edit` changed since the last good point (paths only), counts consecutive verify failures and, at `retry_after`, calls `SnapshotStore::restore_files(snapshot, paths)` (path-scoped restore: files absent from the snapshot are deleted; nothing else is touched, never a `reset --hard`). The good point is the last snapshot taken after a passing verify. The model gets one message (reverted paths, bounded last failure output, "choose a different approach"); each rollback is a `Log` event prefixed `[rollback]`. Without snapshots it behaves as `report` and `doctor` warns.
- **Candidates (M39b):** `[verify] candidates = k` (1–5). After a rollback-eligible failure, `recovery.rs` asks the model (higher temperature, tool-less, same context + failure output) for up to `k` alternative edit calls, applies each from the restored state and keeps the first whose `verify` passes; otherwise restores and reports. Each attempt is a `[candidate]` `Log` event.
- **Per-model overrides (M39c):** `[models."<id>"]` → `config::ModelOverride` (`deny_unknown_fields`), resolved by `Config::model_override(id)` (exact id, then the most specific glob). Applied in `build_capabilities` (tier, edit_format, native_tools), `wiring::apply_cli_overrides` (temperature) and `ReactLoop::with_model_overrides` (tool_output_cap, max_parallel_tools, verify_tiers). `models` is dropped from untrusted project config except `max_parallel_tools = 1`. `okeanos models show <model>` prints effective values with their source.
- **Eval suite (M39d):** `eval::weak_model_suite()` builds the fixed task set from embedded fixtures (written to a temp dir; no network). `okeanos eval --suite weak-model [--model M] [--compare]` writes/compares `.okeanos/evals/<model>.json` (`EvalReport` + pass rate, tool-call validity, iterations, tokens, stalls). Session stats count validity/stalls from `[stall]`/`[invalid-call]` `Log` events and tool results.
- **Behaviour-based tier (M39e):** `harness/react/recovery.rs` counts calls vs. invalid ones (schema failures, unknown tools, text-parse failures, stalls). Below `MIN_VALIDITY` after `MIN_CALLS` the loop lowers the tier once per step (`tool::tier::downgrade_registry`, `Conversation::lower_tier`: tools, tier prompt, caps, goal pinning), emits a `[tier]` notice and records it via `model::profile::save` (`<cache>/okeanos/model_profiles.json`). `wiring::apply_cli_overrides` reads it back only when no explicit tier is configured. It never raises a tier.

## Observability, tracing and evals

- **Logs** go to stderr (never stdout); in TUI mode only to `OKEANOS_LOG_FILE`.
- **Span trace:** `--trace[=PATH]` or `OKEANOS_TRACE` writes JSONL spans (`run`, `iteration`, `model_call`, `tool_call`, `compaction`) to `.okeanos/traces/`.
- **Session log** records `RunMeta` (version, model, prompt/tool hashes) and a per-attempt `ModelCall` (TTFT, latency, usage, cost, errors). `Token`/`Thinking`/`ToolOutput` deltas are not persisted. Lines are scrubbed of secrets; set `OKEANOS_LOG_REDACT=0` to disable.
- **OTLP export (optional):** build with `--features otel` and set `OTEL_EXPORTER_OTLP_ENDPOINT`; the same spans are sent over OTLP/HTTP.
- **Commands:** `okeanos stats|export|replay <session>` and `okeanos eval <suite.json> [--baseline F] [--out F]` (or `--suite weak-model`, see M39). Eval runs tasks on fixture copies, optionally replaying a recorded session via `OKEANOS_REPLAY_SESSION`.

## Dependency rules

- **Primary crates:** ratatui + crossterm (TUI), tokio `current_thread` (runtime), reqwest with rustls (HTTP), clap derive (CLI), thiserror (lib errors) + anyhow (bin), serde + serde_json (JSON), toml (config), tracing + tracing-subscriber `json` (logging), gix (git), jsonrpsee feature-gated (RPC). + crossterm (TUI), tokio `current_thread` (runtime), reqwest with rustls (HTTP), clap derive (CLI), thiserror (lib errors) + anyhow (bin), serde + serde_json (JSON), toml (config), tracing + tracing-subscriber `json` (logging), gix (git), jsonrpsee feature-gated (RPC).
- **Diff crate (M40):** `similar` (3.x, default features: text diffing only, pure Rust, no dependencies) builds the unified diffs behind `edit`/`write`/`delete` previews in `src/tool/diff.rs`. It is used only there; the TUI parses the resulting unified text and never depends on it.
- **No C dependencies** in the primary tree: avoid git2, openssl, rapidjson. Build with `--target x86_64-unknown-linux-musl` for full static.
- **Platform process-control crates (M29):** `nix` (`signal`, Unix-only target dependency) for process-group signalling and `windows-sys` (Windows-only target dependency, features `Win32_Foundation`/`Security`/`System_IO`/`System_JobObjects`/`System_Threading`) for Job Objects. Both are raw-binding crates with no C code; neither is compiled on the other platform. tokio additionally enables `io-util` and `sync`.
- **TUI input crates (`tui` feature):** `arboard` (`default-features = false`, so no image support) for the system clipboard in the input composer, and `unicode-width` (0.1, the version ratatui 0.28 uses) to map mouse columns to text columns. `arboard` is pure Rust on all targets (Win32 via `clipboard-win`, `objc2` on macOS, `x11rb` on Linux; no Wayland feature), so musl static builds stay C-free. Both are used only from `src/ui/`.
- **Feature flags:** `tui` and `config-file` (default; `tui` also enables `toml` for theme files, and the `okeanos` binary requires `config-file`); `rpc` (jsonrpsee HTTP/WebSocket), `mcp` (MCP client), `otel` (OTLP export), `markdown` (pulldown-cmark + syntect rendering), `mock-provider` (test-only MockModel), `simd-json` (performance opt).
- **Config crate rule:** `toml` is added only for config parsing; it sits in the CLI/config layer, never in the harness `lib`.
- **Layering rule:** `src/lib` (harness) depends only on model/tool/perm/context/session/snapshot/events — never on `ui`, `headless`, or `cli`. UI and headless depend on the harness, not vice versa. Sub-agent delegation (`src/harness/subagent.rs`) is part of the harness lib; it uses `ReactLoop`, `ToolRegistry`, `Policy`, `CostTracker`, `Conversation`, `SnapshotStore` — all harness-internal.
- **No circular dependencies** between subsystems.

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
- **Session log:** Append-only JSONL with optional rotation/compression (`src/session/`), which doesn't affect the loop. **Sub-agent events are tagged with `subagent_id` in the parent's log for traceability.**
- **Workspace isolation:** `branch` mode creates git worktrees via gix; cleanup on sub-agent completion. Number of concurrent worktrees bounded by spawn budget. No persistent disk growth.

## Tooling, skills and extensibility

- **Tool order** is deterministic (BTreeMap) for prompt-cache stability; per-tier sets come from `tool::builtin_registry`.
- **read** is line-numbered with offset/limit; **grep** uses the ignore crate (gitignore, glob filter, context); **glob** finds files; **edit** is available on every tier.
- **MCP**: parallel connect, per-call `timeout_secs`, one reconnect, stderr drained, spec cache (DeferCached), tool deferral behind `tool_search` when more than `defer_tools_over` tools exist, project `.mcp.json`. Unannotated MCP tools require approval (Network). Streamable HTTP runs over rustls/ring (pure Rust).
- **MCP OAuth (M35)**: Streamable HTTP servers without `bearer_token` use rmcp's `auth` flow (`src/tool/mcp/oauth.rs`). `okeanos mcp login <server>` discovers the authorization server (RFC 9728/8414), registers a client (pre-registered, CIMD or dynamic registration; PKCE), opens the browser and receives the redirect on a one-shot `127.0.0.1` listener (5 min timeout). Tokens and the client id live in a per-server JSON file `<data_dir>/okeanos/mcp-auth/<name>-<hash(url)>.json`, written atomically with mode `0600` on Unix, never in config, logs or the session log. On connect the stored credentials are loaded; rmcp refreshes the access token transparently and the refreshed token is re-saved. A rejected/expired grant surfaces as "run `okeanos mcp login <server>`". `okeanos mcp logout <server>` deletes the file. A static `bearer_token` takes precedence. Adds only pure-Rust crates (`oauth2` via rmcp `auth`; `reqwest` 0.13 to name the client type); no C dependencies.
- **Multimodal MCP results (M34)**: `render_result` keeps text + placeholders and returns accepted image blocks in `ToolExecutionResult.images`; the ReAct loop attaches them to the tool message (`MessageExtras.images`) only if `ModelCapabilities.vision` is true (catalog `vision`, override `[model.capabilities] vision`; default false). Adapters: Anthropic puts image blocks inside `tool_result`; OpenAI Responses uses `input_image` in `function_call_output`; OpenAI Chat and Google append images as a user message/part after the tool results. Pruned tool results drop their images.
- **Built-in MCP servers**: `context7` (library docs, `https://mcp.context7.com/mcp`) and `gh_grep` (GitHub code search, `https://mcp.grep.app`) are connected by default as read-only Streamable HTTP servers (no login, no approval prompts, 8s connect budget, `DeferCached` startup unless `[mcp] startup_policy` is set; tools are deferred behind `tool_search`). Failures are non-fatal (offline works). Query text is sent to those third-party services: disable all with `[mcp] builtin_servers = false` or one via `[[mcp.servers]] name = "gh_grep" enabled = false`. `read_only = true` on any server downgrades its tools to the Read category.
- **Web fetch (M50)**: `web_fetch` is a Network-category built-in for mid/frontier tiers. Host-scoped permission rules (`web_fetch:docs.rs`) govern redirects as well as the initial tool call; every redirect is denied unless policy returns `Allow`. Manual redirects, DNS pinning, private/special-address checks, disabled proxy environment, request/response caps and the untrusted-content wrapper are implemented in `src/tool/builtin/web_fetch.rs`. Uses `reqwest`; no new dependency is added.
- **Skills**: <root>/<name>/SKILL.md with frontmatter; only a name/description index is in the system prompt and the skill tool loads bodies. Roots: configured dir, .okeanos/, .claude/, .agents/ skills (project, then home).
- **Hooks and checks**: [[hooks]] events `PreToolUse`, `PostToolUse`, `UserPromptSubmit`, `Stop`, `SessionStart`, `SubagentStop` (regex matcher, command, `fail_closed`). Matching hooks run concurrently. Exit 2 blocks (stderr is the reason); stdout may be JSON `{"decision":"allow|ask|deny","reason","updated_input","additional_context"}` (block > ask > allow; `updated_input` rewrites tool args before the policy check) or plain text added as context. M49 `[[checks]]` are a narrower stop-time front end: they run only after successful file changes and route every process through the `run` policy and sandbox boundary. Stop hook/check feedback makes the model continue for at most 3 rounds. Tool hooks run for parallel read batches and sub-agents too.
- **Permissions**: `harness::gate::evaluate` is the single path (PreToolUse hooks, then `Policy`) used by serial, parallel and sub-agent calls. `[permissions]` `deny`/`ask`/`allow` rules (`tool[:pattern]`, deny > ask > allow); `run` commands are normalized past global flags (`git -C x push` is `git push`); unparseable ones can't be session-granted. Modes: default, accept-edits, plan, yolo (`--permission-mode`, Shift+Tab). Sub-agents inherit deny/ask rules and the mode. `read`/`grep` skip credential files unless `protect_secrets = false`; `run` path-checks common mutating programs against the write roots. Windows has no OS sandbox backend (`okeanos doctor` reports it).
- **Project trust**: `okeanos.toml`, `.mcp.json` and `.okeanos/agents/*.toml` are trusted per directory by content fingerprint (`okeanos trust [--revoke]`, `OKEANOS_TRUST_PROJECT=1`, prompt on first interactive run). Untrusted projects only contribute a restrictive overlay (context/cost/ui/snapshots/compaction/tool_cache, model basics, `deny`/`ask`, plan mode, a sandbox); hooks, checks, MCP, providers, agents and allow rules are ignored.
- **ACP**: okeanos::acp provides the JSON-RPC/event translation layer; run it with `okeanos --acp` (stdio, newline-delimited JSON-RPC; supports session/new, session/prompt, session/cancel and session/request_permission).
