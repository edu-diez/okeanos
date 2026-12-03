# Roadmap

Where okeanos is, how work is organized, and what is next. For the full release history see [CHANGELOG.md](../CHANGELOG.md); for requirements see [design/product-spec.md](design/product-spec.md).

**Current version:** `0.38.0` (pre-1.0: any minor release may contain breaking changes).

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
| 0.36.0 | M44 | Draft and queue: the composer stays editable while a turn runs, `Enter` queues the prompt (muted `queued` rows, `N queued` in the hint row), the oldest is sent when the turn ends normally, a cancelled or failed turn holds the queue (`Enter` sends, `↑` edits, `Esc` clears), slash commands that need an idle loop say so instead of a disabled box |
| 0.37.0 | M45 | Steering: `Enter` during a turn sends the message to the running agent (read at its next step, never between a tool call and its result), `Alt+Enter` queues for after the turn; a `steered` user `message` in the event stream and session log, RPC/WebSocket `steer`, pending `steering` rows |
| 0.38.0 | M46 | `/context` next-request token breakdown (system prompt, tool schemas per tool, instruction files, memory/skills indexes and history), matching RPC/WebSocket `context`, and per-tier prompt/schema regression budgets |

## Next

The conversation-pane milestones (M40, M41, M42, M43) have all shipped, and so have M44–M46. The pane now renders user and assistant messages, thinking, diffs, notices, questions, queued prompts, tool calls and results. The remaining planned work is M47–M50 ("quality at low token cost"), below; other work starts from the ideas further down or from a fresh roadmap entry, following the usual rules: update `tui-design.md` (and `product-spec.md` with new `FR-*`, each mapped to a test) in the same change, keep headless/RPC event parity (tui-design §7), and finish with `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings` and `cargo test`. Visual changes need design review (AGENTS.md).

### Shipped: input while the agent works (M44 in 0.36.0, M45 in 0.37.0)

Before M44 the composer was disabled for the whole turn: the user could only watch or cancel with `Esc`/`Ctrl+C`, and cancelling discarded the run. M44 lets the user draft and queue the next prompt; M45 adds steering the run itself. Each shipped on its own, as a minor version.

#### M44: draft and queue (shipped in 0.36.0; UI only, no change to the ReAct loop)
Spec: FR-74, `tui-design.md` §5.1/§5.9. Code: `ui/prompt_queue.rs` (the queue and its hold rule), `InputComposer::set_busy`/`on_queue` (the composer queues instead of sending while busy), `ConversationPane::set_queued` (the muted rows) and `TerminalApp::take_next_queued`, which the interactive loop polls after the composer.

Decisions taken:
- Cap of 5 queued prompts; a full queue keeps the text in the composer and says so.
- `↑` on an empty composer takes the newest queued prompt back to edit it (also during a turn).
- `Esc` during a turn cancels the turn only. After a cancelled or failed turn the queue is held (kept and visible, not sent); `Enter` on an empty composer sends the next one, `↑` edits, and `Esc` at idle clears the queue.
- Slash commands are never queued; `/model`, `/undo`, `/redo` and `/compact` during a turn say they are available when the turn ends.
- Queued prompts are not session-logged until they are sent (they then log as the normal user message), so a crash drops them. M45 can revisit this if it logs steering messages.

#### M45: steering (shipped in 0.37.0)
Spec: FR-75, FR-76, `tui-design.md` §5.9/§7. Code: `harness/steering.rs` (`SteerInbox`), `harness/react/steer.rs` (`inject_steering`, called from `prepare_iteration`), `Conversation::add_steering_message`, `MessageExtras::steered`, `headless::SteerParams` (RPC `steer`), `InputComposer::on_steer`, `TerminalApp::steer_inbox`/`reclaim_unsent_steering` and `ConversationPane::set_steering`.

Decisions taken:
- No new event type: a steering message is a `message` (role `user`) with `extras.steered: true`. It is emitted and session-logged when the loop takes it, so `--resume` restores it and old logs are unaffected. Statistics do not count it as a turn.
- Keys: `Enter` steers, `Alt+Enter` queues for after the turn (M44). Chosen because a message typed during a turn most often corrects the run, and `Alt+Enter` is free in the composer.
- Delivery only between iterations. A model call or tool batch in progress finishes first; `Esc` still interrupts separately. A reply that would end the turn does not while a message waits, so the message always gets an answer. Provider retries and compaction never drop a message.
- The inbox accepts messages only while a turn runs (at most 5). What the turn did not pick up (it ended, failed or was cancelled first, or the inbox refused it) goes to the front of the TUI queue, in order, instead of being lost; `run` (RPC) logs a warning for it.
- A message that does not fit the context cap tries one compaction, then ends the turn with the cap error and stays in the inbox. A hook-blocked message is dropped with a warning. Stall detection restarts on each message. The small-tier goal reminder restates the original request together with the steering messages.
- Sub-agents are not steerable. A question card or approval modal still takes every key, so the composer cannot send while one is open; RPC messages wait for the next boundary.
- The pending message is TUI state (muted `steering` rows), not an event.
- Queued (M44) prompts are still not session-logged until they are sent.
### Shipped: quality at low token cost (M46 in 0.38.0)

M46 adds `/context` to the TUI and a matching `context` method to JSON-RPC and WebSocket RPC. The shared `ContextBreakdown` is refreshed just before each model request and counts the actual assembled request, tool schemas, prompt-source sections and current history with `TokenCounter`. It identifies per-file instruction truncation; doctor output was left unchanged. Component rows are parts of the system-prompt total; tool schemas for text-only models are shown separately but not charged twice in the request total.

The tier budget test uses the default built-in registry (`StrReplace` edit for small; each larger tier's default edit format) and bundled system prompt. Baseline schema figures are recorded in the corresponding test and the thresholds below; changing a tool description/schema or adding a built-in tool requires an intentional threshold update.

| Tier | Prompt tokens (max 1,000) | Built-in schema tokens (ceiling) |
|---|---:|---:|
| Small | 233 | 785 |
| Mid | 230 | 1,566 |
| Frontier | 239 | 1,566 |

No single schema dominates enough to trim: the largest is `grep` at 221 estimated tokens on small and `ask` at 259 on mid/frontier. `/context` reports omitted instruction bytes per file; no separate `doctor` output was added.

### Planned: quality at low token cost (M47–M50)

Goal: close the quality gap with heavier agents without growing the fixed per-turn overhead (system prompt, tool schemas, instructions, memory), which is sent on every model call. Each milestone ships on its own as a minor version, after M46. M47–M50 are independent of each other.

Rules for M47–M50:
- Every new tool schema or prompt line has to justify its cost against the M46 budget test. New tools are registered only through `tool::builtin_registry` and stay out of the small tier unless stated; prompts never list tools.
- Token figures are estimates and are labelled as such.
- Spec and docs per milestone: new `FR-*` in `product-spec.md` mapped to a test, `architecture.md` where a component or dependency is added, `tui-design.md` for anything visible, and headless/RPC parity for any new surface (tui-design §7).

#### M47: cache-aware cost
- Today cache reads and writes are already captured per call (`Usage.cache_read_tokens`/`cache_write_tokens` for Anthropic, OpenAI chat and responses, and Google) and `okeanos stats` reports a cache hit rate, but `estimate_cost` in `context/tokens.rs` does not price them, so the status bar and the session cost cap treat a cached token like a fresh one.
- Price cache reads and cache writes separately when the catalog (models.dev-derived, `model/catalog.rs`) has the rates; a TOML override can set them for other models. Unknown cache pricing fails closed to the plain input rate with a warning, never to $0. The session cap and the per-turn warning use the cache-aware figure, still labelled as an estimate.
- The status bar shows cached input tokens next to input and output, so the user can see that the byte-stable prefix pays off. Headless and RPC `status` carry the same field.
- Tests: pricing with and without cache rates, fail-closed on missing rates, cap enforcement with cached tokens, and a mock-provider session whose second call reports cache reads.

#### M48: outline for large files (pure Rust, no tree-sitter)
- Goal: let the model see a file's structure (functions, types, headings, with line numbers) before reading any of it, so it reads the right window with `read`'s `offset`/`limit` instead of the whole file.
- Regex/line-based extraction for Rust, Python, JavaScript/TypeScript, Go, Java/Kotlin/C#, C/C++ and Markdown headings, with no new C dependency (tree-sitter stays out, see M25). Unknown languages return a clear "no outline for this file type, use `read`" result, never an empty success.
- Decision to take at design time: a new read-only `outline` tool or an `outline: true` parameter on `read`. Prefer the parameter if the M46 budget shows a new tool costs more than the parameter does; it also reaches the small tier without changing its tool set.
- Read-only: no approval, covered by the TTL cache (src/tool/cache.rs) and invalidated by writes; output capped in bytes with the usual head/tail overflow marker; `read`/`grep` secret-file protection applies.
- Tests: per-language fixtures (nested items, impl blocks, decorators, generics), a file that is not text or too large, cache invalidation after an edit, and the budget test from M46.

#### M49: checks on stop
- Goal: the model finds out about build, type and lint errors without spending turns exploring or re-running commands itself, and the feedback stays small.
- A `[checks]` config (name, command, optional file globs, timeout) runs after a turn that changed files, once at stop rather than after every edit, reusing the `Stop` hook mechanism (a blocking stop makes the model continue, at most 3 rounds). Only failures are fed back, as the tail of the output capped at a small byte limit, with the exit code and a truncation marker; a passing run adds nothing to the context.
- Every command goes through `Policy::check` and the sandbox like any `run` call (process category, approval rules, env scrubbing, interruptible with `exit_code`, `timed_out` and `cancelled` in the result). Like hooks, `[checks]` only load from trusted project config; untrusted projects ignore them.
- Ship with documented recipes (Rust: `cargo check`; TypeScript: `tsc --noEmit`; Python: `ruff`/`mypy`) and an `okeanos init` comment block, not on by default.
- Decision to take: build this on the existing hook machinery with a thinner `[checks]` front end, or document a plain `Stop` hook recipe only and skip the new config if that already gives the same result.
- Tests: no run when nothing changed, a failing check makes the model continue, the round cap, output truncation, a timed-out and a cancelled check, and the untrusted-project case.

#### M50: web fetch (search as a follow-up)
- A `web_fetch` tool (mid and frontier tiers) that takes a URL and returns readable text, using the existing `reqwest`/rustls client. Network category, so every call goes through `Policy::check`; `[permissions]` rules can allow domains (`web_fetch:docs.rs`). HTML is converted to plain text or Markdown in pure Rust (a new dependency means updating the rules in `architecture.md`).
- Safety: http(s) only, a redirect limit that re-checks each hop against the policy, a response size and time cap, and blocking of loopback, private and link-local addresses (including cloud metadata endpoints) unless explicitly allowed. Fetched text is untrusted input and is returned wrapped and labelled as such, so it cannot widen permissions or be mistaken for instructions.
- Output follows the usual byte cap with head/tail truncation; truncated output counts against the context cap. No TTL cache, since a network call is not a read-only tool in the sense of FR-35.
- Follow-up, not in this milestone: `web_search` through a configured provider. It needs an API key through `{env:VAR}` or `{file:path}` (never committed) and fails closed when the key is missing, so it is a separate decision.
- Tests (mock HTTP server, no real network): policy deny and ask, redirect to a blocked address, oversize body, non-text content type, timeout and cancellation, and prompt-injection text staying inside the labelled wrapper.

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
