# Roadmap

Where okeanos is, how work is organized, and what is next. For the full release history see [CHANGELOG.md](../CHANGELOG.md); for requirements see [design/product-spec.md](design/product-spec.md).

**Current version:** `0.43.0` (pre-1.0: any minor release may contain breaking changes).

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
| 0.39.0 | M47 | Cache-aware cost estimates from catalog/TOML input and cache-read/write rates; cached input token totals in TUI and status events; cache-aware session caps and per-turn warnings |
| 0.40.0 | M48 | `read` outlines declarations/headings with line numbers before file contents for common languages; cached, read-only and available to every tier |
| 0.41.0 | M49 | Trusted-project stop-time checks, permission-gated through the normal `run` process path |
| 0.42.0 | M50 | Policy-gated `web_fetch` for mid/frontier models, with checked redirects, DNS/address filtering, bounded readable responses and untrusted-content labeling |
| 0.43.0 | — | Distribution: npm installs the prebuilt binary for the host OS and architecture without install scripts |

## Next

The conversation-pane milestones (M40, M41, M42, M43) have all shipped, and so have M44–M50. The pane now renders user and assistant messages, thinking, diffs, notices, questions, queued prompts, tool calls and results. Other work starts from the ideas further down or from a fresh roadmap entry, following the usual rules: update `tui-design.md` (and `product-spec.md` with new `FR-*`, each mapped to a test) in the same change, keep headless/RPC event parity (tui-design §7), and finish with `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings` and `cargo test`. Visual changes need design review (AGENTS.md).

### Planned: smaller change contexts and correct ACP workspace scope (M51–M52)

These are two separate changes, not a harness rewrite. Neither is implemented or released. Their code map and intended boundaries live in [architecture.md: planned harness maintenance](architecture.md#planned-harness-maintenance-m51m52). M52 does not depend on M51 and can ship first.

#### M51: split the ReAct implementation by change concern

Goal: make a typical change readable from a small module and its focused tests instead of requiring all of `harness/react/mod.rs`. The intended saving is implementation-agent context through selective reads, not okeanos' runtime prompt or schema tokens; there is no measured token-saving claim yet.

Scope:
- Extract existing code and colocated tests along the architecture map, preserving public import paths and behavior. Keep the existing dispatch, authorization, recovery, compaction, steering and check modules rather than introducing a second framework.
- Start with mechanical moves (types, setup, prompt preparation, provider requests, persistence/events and tests). Group private turn-local state only where reset lifetimes are verified; do not turn optional dependencies into a generic service container.
- Keep each extraction reviewable and behavior-preserving; do not mix it with the ACP fix.

Acceptance:
- For representative changes to prompt assembly, provider retry/streaming, and event persistence, document the relevant implementation and test paths in the architecture map. Record before/after bytes or estimated tokens for those read sets using the same measurement method; include required shared helpers and report cases that do not improve. File count or line count alone is not proof of savings.
- Existing tests preserve native/text tool execution, validation-before-execution, retry caps, context/cost limits, streaming event order, approvals/questions, steering, cancellation and session logging. Add characterization tests only where an extraction exposes a missing lifecycle invariant.
- Public API paths, serialized events, session format, prompts, tool schemas, model tiers and default behavior remain unchanged. No new dependency or configuration surface.
- Required fmt, all-target/all-feature Clippy and test checks pass. Ship as a patch per the versioning rules; no user-visible changelog entry is needed for mechanical moves alone.

#### M52: bind ACP tools to the session workspace

Goal: a session created with `session/new.cwd` uses that workspace for file and process execution, even when it differs from the launch directory; another live session cannot replace its execution roots.

Evidence so far: the existing `tool::workspace::tests::blocks_outside_root_and_dotdot_escape` test passed, confirming that the confinement check rejects a target outside the supplied roots. Code inspection found roots installed once in `modes::run_with_prompt`, whereas `acp_new_session` accepts a separate `cwd`. This is not yet a full ACP reproduction; begin with a failing mock-provider integration test, not a live paid model call.

Acceptance (proposed regression cases, not existing tests):
- `acp_session_cwd_controls_tools`: launch from A, create a session in unrelated B, and have a mock model call the real tools. Approved write/edit/delete operations affect B, not A; relative reads resolve in B, and `run` reports B as its working directory.
- `acp_sessions_keep_independent_roots`: create sessions in B and C, interleave their tool calls, and verify that neither acquires the other's write roots or changes the other's process working directory. Exercise the normal approval gate, including a denied call that makes no change.
- `acp_session_scope_fails_closed`: invalid/non-directory `cwd` or invalid required roots return an actionable error without weakening another session's confinement; explicit extra write roots, protected paths and symlink/`..` checks retain their intended behavior.
- File guards and foreground/background process execution use the same session-scoped roots. Test sandbox command construction without platform helpers; where a backend is available, also verify actual workspace-write confinement with a bounded local process.
- Existing non-ACP modes and sub-agent workspace modes retain their intended roots and policy/approval semantics. No process-global CWD or root mutation is used to switch between concurrent sessions.
- Update the relevant existing requirements (FR-13, FR-19, FR-48 and FR-50) and their test mapping when implementing; update architecture's current-state descriptions and the changelog then. No visual change or new event is expected. Required fmt, all-target/all-feature Clippy and tests pass; treat correction of existing workspace behavior as a patch.

### Planned: per-model reasoning levels (M53)

Not implemented or released. Requirement: [FR-83](design/product-spec.md); UI: [tui-design §5.12a](design/tui-design.md); code map: [architecture.md: reasoning levels](architecture.md#planned-reasoning-levels-m53).

Goal: pick the reasoning level from the list the active model actually accepts (`low`, `high`, `xhigh`, `max`, or whatever a provider defines) at runtime, without code changes when a gateway changes.

Motivation: `[model] reasoning` is a fixed `off|low|medium|high` enum set only in config. For `kind = "openai-compatible"` it is sent as OpenRouter's `reasoning: {effort}`. A probe of one corporate gateway (Anthropic model, `/chat/completions`) showed it validates a top-level `reasoning_effort` against `low|medium|high|xhigh|max`, rejects `none` with HTTP 422, and publishes no per-model level list; whether it ignores `reasoning: {effort}` or `thinking: {budget_tokens}` could not be established from adaptive-thinking output. So the level list cannot be discovered from the provider and must be declared, and the OpenAI-compatible request shape must be configurable.

Scope:
- Replace the `ReasoningLevel` enum with an opaque level plus a per-model list (user `reasoning_levels`, then a small bundled table for built-in providers, else none). Always offer `default` (send nothing).
- Make `kind = "openai-compatible"` send top-level `reasoning_effort` by default, keep OpenRouter's shape for OpenRouter's URL, and allow a `reasoning_body` template with a `{level}` placeholder for anything else.
- Add `/thinking`, `--reasoning`, RPC `set_reasoning`, an optional `status.reasoning` and a status-bar suffix.

Acceptance: the FR-83 test list; no network in unit tests; existing configs with `reasoning = "low|medium|high"` keep working where a list contains them and otherwise fail with a message naming the valid levels (a deliberate behaviour change from today's silent ignore, called out in the changelog). Ship as a minor version.

### Planned: capabilities from the provider's model listing (M54)

Not implemented or released. Requirement: [FR-84](design/product-spec.md); code map: [architecture.md: listing capabilities](architecture.md#planned-capabilities-from-the-model-listing-m54). Independent of M53; both touch config, so land one first and rebase the other.

Goal: switch to, and run, any model whose provider says what it can do, without it being in the bundled catalog.

Motivation: `/model` refuses a model that is not in the models.dev catalog ("capabilities … are unknown"), yet the listing okeanos already fetches carries them. One corporate gateway's `/models` entry states context size, max output, tool/vision/reasoning support, per-million prices and a model type; `parse_model_ids` keeps only the id. Catalog prices also come from first-party listings only, so a reseller or gateway with its own price shows a wrong cost estimate.

Scope:
- Keep per-model metadata from the listing: parsers for the built-in providers' documented shapes, a generic reader for `openai-compatible`, and a `listing_fields` mapping for anything else.
- Layer it between the catalog and explicit config; fail closed with an error naming the missing field when context size or tool support stays unknown; let `[models."<id>"]` declare capabilities.
- Prefer listing prices in the cost estimate, keyed by provider and model.
- Cache listings per provider for startup, refreshed in the background, with one bounded fetch only when nothing is cached.

Acceptance: the FR-84 test list, with no network in unit tests (mock HTTP on localhost); no new dependency, event or UI element; the two TUI docs updated as above. Ship as a minor version.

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
| Small | 233 | 809 |
| Mid | 230 | 1,692 |
| Frontier | 239 | 1,692 |

No single schema dominates enough to trim: the largest is `grep` at 221 estimated tokens on small and `ask` at 259 on mid/frontier. `/context` reports omitted instruction bytes per file; no separate `doctor` output was added.

### Shipped: cache-aware cost (M47 in 0.39.0)

M47 uses models.dev cache-read/cache-write rates in model-usage cost estimates, with user `[models."<id>"]` overrides for plain and cached input/output prices. When a cache-specific rate is missing, its tokens are conservatively priced at the plain input rate and a warning is logged. Session spending and the once-per-turn warning use cache-aware estimates. The `status` event includes cumulative cache-read tokens, shown beside input/output in the TUI and preserved for headless/RPC consumers.

### Quality at low token cost (M48–M50)

Goal: close the quality gap with heavier agents without growing the fixed per-turn overhead (system prompt, tool schemas, instructions, memory), which is sent on every model call. Each milestone ships on its own as a minor version, after M46. M48–M50 are independent of each other.

Rules for M48–M50:
- Every new tool schema or prompt line has to justify its cost against the M46 budget test. New tools are registered only through `tool::builtin_registry` and stay out of the small tier unless stated; prompts never list tools.
- Token figures are estimates and are labelled as such.
- Spec and docs per milestone: new `FR-*` in `product-spec.md` mapped to a test, `architecture.md` where a component or dependency is added, `tui-design.md` for anything visible, and headless/RPC parity for any new surface (tui-design §7).

#### Shipped: outline for large files (M48 in 0.40.0)

`read` now accepts `outline: true` and returns line-numbered declarations for Rust, Python, JavaScript/TypeScript, Go, Java, Kotlin, C#, C/C++, or Markdown headings, without returning file bodies. The line-based extractor uses the existing pure-Rust `regex` dependency; no tree-sitter or new dependency is needed. The option remains part of `read` rather than a new tool: this keeps it available to the small tier and costs 24 estimated schema tokens, versus adding another tool schema. The M46 regression budgets are now 809 tokens (small) and 1,692 (mid/frontier); prompt budgets are unchanged. Output respects the file-size and byte caps, read's secret protection, TTL cache and write invalidation. Unsupported extensions, binary and invalid UTF-8 files produce clear errors. There is no new TUI or RPC/event surface.

#### Shipped: checks on stop (M49 in 0.41.0)

Trusted-project `[[checks]]` commands run once at a stop after successful file changes, with optional `files` globs and a timeout. They use the normal `run` Process category, permission/approval gate, sandbox, environment scrubbing and interruptible process-tree execution. Only bounded failure tails with an exit status are added to the conversation; passing checks add no context. Stop hook and check feedback share the existing three-continuation cap. `okeanos init` documents optional Rust (`cargo check`), TypeScript (`tsc --noEmit`) and Python (`ruff check .`, `mypy .`) examples; checks are off by default and ignored from untrusted project config. The M46 prompt/schema budgets are unchanged.

#### Shipped: web fetch (M50 in 0.42.0)

`web_fetch` is a Network-category built-in for mid/frontier models. It fetches HTTP(S) pages with the existing `reqwest`/rustls client, returns readable HTML/plain text/JSON/XML under a 1 MiB body cap and 20-second total timeout, and applies ordinary tool-output truncation. It manually follows up to five redirects only when the destination passes the configured policy; DNS answers are pinned per request, proxies are disabled, and private, loopback, link-local, special-use and known metadata addresses fail closed unless explicitly allowed by policy. Returned page content is labelled untrusted. No cache or UI/RPC/event surface was added; the M46 prompt budget is unchanged and the mid/frontier schema ceiling is 1,692 tokens. Tests use a loopback mock HTTP server and no external network. A future `web_search` provider integration remains a separate decision because it requires a user-configured API key.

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
2. Bump the version in `Cargo.toml`, `Cargo.lock` and `package.json`, including its platform `optionalDependencies`.
3. Add an entry to [CHANGELOG.md](../CHANGELOG.md).
4. Tag the commit `vX.Y.Z`. CI checks the npm, Cargo and tag versions match, publishes the GitHub Release, then publishes the platform packages and `okeanos` to npm using the `NPM_TOKEN` repository secret. The token must have permission to publish all six packages and bypass 2FA for automated publishing if required.
