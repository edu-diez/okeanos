# Roadmap

Where okeanos is, how work is organized, and what is next. For the full release history see [CHANGELOG.md](../CHANGELOG.md); for requirements see [design/product-spec.md](design/product-spec.md).

**Current version:** `0.35.0` (pre-1.0: any minor release may contain breaking changes).

## How we work

- Work is split into small milestones (`M<n>`), each delivering one testable thing in 1–3 sessions.
- A milestone is done when the spec docs are updated, tests pass, and CI is green (`cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test`).
- User-visible milestones bump the minor version and are tagged `v0.x.0`; refactors and fixes bump the patch version.
- Detailed scope, acceptance criteria and definitions of done for each milestone are in the git history of this file (before the rewrite) and in the commit that implemented it.

## Shipped

### MVP (v0.1.0)

| Milestone | Deliverable |
|---|---|
| M0–M0.5 | Scaffolding, CLI, completions, `init`, `config validate`, `doctor`, `sessions` |
| M1 | Global and project config with `{env:VAR}` / `{file:path}` secrets |
| M2–M3 | Core ReAct loop, `Model` trait, hard context cap, model capabilities and tiering |
| M4–M6 | Tool system, text-based tool calling, approval policy, built-in tools, interruptible execution |
| M7–M8 | Rate-limit handling and fallbacks, JSONL session log and `--resume` |
| M9–M11 | OpenAI-compatible provider, cost budget, edit formats |
| M12–M12.5 | TUI shell, config and input UX, generation interruption |
| M13 | Git snapshots with `/undo` and `/redo` |
| M14–M15 | Headless and RPC mode, Apple Silicon builds |
| M16–M17 | Thinking channel, tiered tool sets, selective context, config layer cleanup |

### Post-MVP

| Version | Milestone | Deliverable |
|---|---|---|
| 0.2.0 | M18 | Context compaction (basic and LLM-based, `/compact`) |
| 0.3.0 | M19 | Anthropic, OpenAI and Google providers |
| 0.4.0 | M20 | WebSocket RPC transport |
| 0.5.0 | M21 | MCP client |
| 0.6.0 | M22 | Session log rotation and compression |
| 0.7.0 | M23 | Tool result caching (TTL, read-only tools) |
| 0.8.0 | M24 | Confirmation for expensive calls |
| 0.9.0 | M26 | Markdown rendering in the TUI (`markdown` feature) |
| 0.11.0 | M27 | Multi-agent delegation, agent profiles, approval bubbling |
| 0.12.0 | M28 | Durable cross-session memory and project instruction files |
| 0.13.0 | M29 | Execution hardening: `run` timeouts, env scrubbing, workspace confinement |
| 0.14.0 | M30 | Optional OS sandbox (`bwrap` on Linux, `sandbox-exec` on macOS) |
| 0.15.0 | M31 | Incremental `tool_output` events |
| 0.16.0 | M32a | Skills, hooks, ACP, MCP overhaul, `glob`, built-in MCP servers |
| 0.17.0–0.21.0 | — | Permissions and guardrails, sub-agent and planning overhaul, model catalog, observability and evals, IO reliability |
| 0.22.0 | M32 | Background processes (`job_output`, `job_kill`) |
| 0.23.0 | M33 | Policy depth: exec-policy files, compound commands, env allowlist |
| 0.24.0 | M34 | Multimodal MCP results |
| 0.25.0 | M35 | MCP OAuth for Streamable HTTP servers |
| 0.25.1 | M36 | Split `main.rs` and `react.rs` into modules (no behaviour change) |
| 0.26.0 | M38 | Weak-model support: tier cleanup, forgiving edits, verification, stall detection |
| 0.27.0 | M39 | Weak-model support, part 2: verified retry, candidates, per-model overrides, eval baselines, behaviour-based tiers |
| 0.28.0 | — | TUI mouse support, working provider setup with model listing |
| 0.29.0 | — | TUI usability pass: slash commands in the prompt, `/model` picker and `/provider`, prompt history, "Jump to latest", wrapped conversation and logs, one-row status bar with MCP chip, consistent pane layout |
| 0.30.0 | M40 | File edits as diffs: `Tool::preview` for `edit`/`write`/`delete`, `diff` on `approval_request` and a `diff` event, diff rows in the conversation and a scrollable diff in the approval modal, `diff_add`/`diff_remove` theme tokens |
| 0.31.0 | M41 | Thinking blocks in the conversation (`[ui] show_thinking`: collapsed, expanded, hidden), live while the model thinks, rebuilt from `Message.thinking` on `--resume` (which now repaints the pane) |
| 0.32.0 | M43 | Inline notices in the conversation: errors (every failed run or turn now emits an `error` event), context warnings (new `context_warning` event), retries, cancellation, compaction and sub-agent outcomes, rebuilt on `--resume` |
| 0.33.0 | M42 | Questions to the user: built-in `ask` tool (read-only, mid/frontier tiers), `question`/`answer` events that pause the loop, a TUI question card (options, `Other…`, free text, dismiss), `asked: … → …` rows rebuilt on `--resume`, headless `unavailable`/stdin answers, RPC and WebSocket `answer`/`list_questions`, sub-agent questions bubbling to the parent |
| 0.34.0 | — | Distribution: `scripts/install.sh` and `scripts/install.ps1` one-line installers that verify checksums, and a static Linux ARM64 release binary |
| 0.35.0 | — | TUI usability pass 2: row-based scrolling with a scrollbar, tool-call rows that say what they do (call and result on one row, live output, spinner), wrapped prompt box, a "working" indicator, no Tool Calls panel, and no default 300 s turn limit |

## Next

The conversation-pane milestones (M40, M41, M42, M43) have all shipped. The pane now renders user and assistant messages, thinking, diffs, notices, questions, tool calls and results. The planned work is M44 and M45 ("input while the agent works", below); other work starts from the ideas further down or from a fresh roadmap entry, following the usual rules: update `tui-design.md` (and `product-spec.md` with new `FR-*`, each mapped to a test) in the same change, keep headless/RPC event parity (tui-design §7), and finish with `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings` and `cargo test`. Visual changes need design review (AGENTS.md).

### Planned: input while the agent works (M44, M45)

Today the composer is disabled for the whole turn: the user can only watch or cancel with `Esc`/`Ctrl+C`, and cancelling discards the run. Other agents keep the input available, so the user can draft the next prompt, queue a follow-up, or steer the run without losing progress. Two milestones, in this order (M45 builds on M44); each ships on its own, as a minor version (0.36.0 and 0.37.0 if nothing else lands first).

#### M44: draft and queue (UI only; no change to the ReAct loop)
- The composer stays editable while a turn runs (a question card or the approval modal still takes every key, as now). Today it is disabled in `InputComposer::set_disabled`, and `TerminalApp::handle_key`, `handle_paste` and the interactive loop (`modes/interactive.rs`: `run_turn`, `pump_ui`) all gate input on `turn_in_progress`.
- `Enter` during a turn queues the prompt instead of sending it. The conversation shows it as a muted `queued` user row, and the composer hint row keeps the working indicator (`Working… · Esc to cancel`) next to a queue count. When the turn ends normally the oldest queued prompt is sent as a normal turn, one at a time. A cancelled or failed turn does not send the queue: it stays visible and the user decides (send, edit, or clear it).
- Slash commands typed during a turn keep today's rules (`/model` is refused during a turn; undo/redo and compaction need an idle loop), now with a clear "available when the turn ends" message instead of a disabled box.
- Decisions to take: a cap on queued prompts, whether `↑` recalls a queued prompt to edit it, and whether `Esc` cancels the turn only or also clears the queue.
- Spec and tests: `tui-design.md` §5.1/§5.9 (queued row, hint row) and a new `FR-*`; unit tests for queueing order, the cancel/failure case, and the composer staying editable at 80×24 and 120×40.

#### M45: steering (needs a loop change and a new event)
- `ReactLoop` gets an input channel (like `with_answer_receiver` and the approval receiver) that it drains in `prepare_iteration`, between iterations only. A pending message is appended as a user message there, never between a tool call and its result, so the conversation history stays valid for every provider. A message sent while a model call is in flight waits for that call to finish, and the interrupt on `Esc` stays separate.
- A new shared event (name to decide, e.g. `user_message_injected` or reusing `message` with a `steered` marker) so the TUI, headless and RPC modes render and log the same thing. It must be written to the session log and rebuilt on `--resume`.
- Headless/RPC: an RPC/WebSocket method to send a steering message to a running turn, validated like `answer`; `--approval-policy` modes and non-interactive `prompt` mode have no source for it and just ignore it.
- In the TUI, `Enter` during a turn becomes "steer now" and the queue from M44 becomes an explicit choice (e.g. `Enter` steers, `Alt+Enter` queues for after the turn). Decide the exact keys at design review.
- Edge cases to cover: sub-agents (steering goes to the top-level loop only), a steering message arriving while a question or approval is open (it waits, the card keeps focus), the context cap and per-turn limits counting the injected message, stall detection resetting on new user input, and cost/context warnings.
- Spec and tests: `product-spec.md` `FR-*` for the channel and event, `architecture.md` (data flow and shared event structs), `tui-design.md` §7 (event table); loop tests with the mock provider (message lands at the next boundary, never inside a tool call/result pair, survives retries and compaction), session-log round trip with `--resume`, and headless/RPC parity.

Decisions taken in M42: no multi-select (a question has one answer; the model can ask again), the composer is not usable while a question is open (the card takes every key, which stays true after M44 and M45), and `Esc`/`Ctrl+C` dismiss the question rather than the turn (a second `Esc` after the card closes cancels the turn).

## Not planned or deferred

| Item | Status | Reason |
|---|---|---|
| M25: tree-sitter symbol scanning | Not planned | Needs C dependencies, which conflicts with the pure-Rust, static-binary rule. Selective context uses ripgrep-style scanning instead. |
| M37: Windows sandbox | Deferred | A native sandbox risks false confidence; WSL2 or containers already provide the Linux sandbox. Until then, Windows `run` is guarded by approvals and path checks only. If revived, start with a time-boxed spike that must pass real-process tests (writes outside the workspace fail, `.git` and `.env*` stay read-only, network blocked by default, the process tree dies with its job), and abandon it otherwise. |

## Ideas

Not committed to; none of these have a milestone yet.

- A `/tier` command to pin a model tier at runtime (today: `model.tier` or `[models."<id>"].tier` in config).
- Persistent shell sessions for `run`.
- Job persistence across sessions, stdin to background jobs, and a TUI job panel.
- Landlock and a network allowlist or proxy for the sandbox.

## Versioning

okeanos follows Cargo's `0.y.z` convention until the CLI, config schema and public API are stable enough to promise semver at `1.0.0`.

| Change | Bump |
|---|---|
| New feature or user-visible behaviour change | Minor (`0.x.0`) |
| Bug fix or no-behaviour refactor | Patch (`0.x.y`) |
| Stability commitment | `1.0.0` |

If several milestones land in one release cycle they can share one minor bump.

## Release process

1. All tests pass and CI is green.
2. Bump the version in `Cargo.toml`.
3. Add an entry to [CHANGELOG.md](../CHANGELOG.md).
4. Tag the commit `vX.Y.Z`.
