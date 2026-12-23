# Roadmap

Where okeanos is, how work is organized, and what is next. For the full release history see [CHANGELOG.md](../CHANGELOG.md); for requirements see [design/product-spec.md](design/product-spec.md).

**Current version:** `0.52.0` (pre-1.0: any minor release may contain breaking changes).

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
| 0.43.1 | — | Session cost estimates are shown by default, using provider-reported usage and known model pricing |
| 0.43.2 | M51 | ReAct implementation and behavioral tests split into concern-oriented modules; no runtime behavior change |
| 0.43.3 | M52 | ACP session CWD controls relative file and process execution, with isolated roots, sandbox settings, environment policy and background jobs |
| 0.44.0 | M53 | Opaque per-model reasoning levels, config/CLI/TUI/RPC selection, provider-aware request shaping and live status reporting |
| 0.45.0 | M54 | Provider model-list metadata for capabilities and pricing, per-provider listing cache, and fail-closed runtime model switching |
| 0.46.0 | — | TUI readability, responsive layout, and provider setup improvements; clearer `run` argument guidance |
| 0.48.0 | M55 | Proactive clarification: model detects ambiguity and uses `ask` tool before acting (system prompt guidance, ambiguity heuristics, calibration to avoid over-asking, integration tests) |
| 0.49.0 | M56 | Data-driven model tiers from coding benchmarks; frontier output budget and prompt; mid prompt tightened; refused calls not re-asked; `--root` working directory and shell-redirect checks; RPC/ACP exit fixes; frontier eval suite |
| 0.51.0 | M57 | Minimal TUI revamp: ocean-accent palette with surface/selection/faint tokens, frameless panes, role glyphs and tinted user blocks, rounded composer with hints in its bottom border and the project folder and git branch in its top border, header with connection dot and sidebar chip, segmented status bar with a context meter, one shared overlay frame with a dimmed backdrop and selection style, golden-frame snapshots |
| 0.50.0 | — | Dependency cleanup: unused and C crates removed (gix, zstd), gzip session segments, reqwest 0.13 on the OS certificate verifier, ratatui 0.30, chrono replaced by jiff, cargo-deny in CI; session rotation no longer overwrites segments and compression runs |

## Next

M58, concurrent TUI tabs with persistent worktree isolation, is implemented and awaiting release.

### Shipped: background `git fetch`

The `[git]` config section (`auto_fetch`, `refresh_secs`, `timeout_secs`) starts a
background task that runs `git fetch` from each configured remote while okeanos
runs inside a git repository. Fetches are best-effort and never surface to the
user. Code map: `src/git/mod.rs`, `src/config/mod.rs` (`GitSection`), wired into
startup in `src/modes/mod.rs`.

The conversation-pane milestones (M40, M41, M42, M43) have all shipped, and so have M44–M50. The pane now renders user and assistant messages, thinking, diffs, notices, questions, queued prompts, tool calls and results. Other work starts from the ideas further down or from a fresh roadmap entry, following the usual rules: update `tui-design.md` (and `product-spec.md` with new `FR-*`, each mapped to a test) in the same change, keep headless/RPC event parity (tui-design §7), and finish with `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings` and `cargo test`. Visual changes need design review (AGENTS.md).

### Shipped: minimal TUI revamp (M57 in 0.51.0)

UI: [tui-design §1–§5, §8](design/tui-design.md). The TUI moves from framed, titled panes to a minimal layout: panes have no frames, roles are told apart by glyphs and tinted surfaces instead of `[user]`/`[assistant]` labels, and only interactive surfaces (the composer and overlays) are framed, in the theme's frame style (rounded by default). Every overlay, picker and status-bar popup now shares one frame, backdrop dimming and selected-row style (`src/ui/components/overlay.rs`), replacing per-component copies. No event, keybinding or behavior changed; headless/RPC parity (§7) is untouched. The text of the main screen, sidebar, approval, palette, question card and welcome overlays is pinned by golden files at 80×24 and 120×40 in both themes.

### Shipped: smaller ReAct change contexts (M51 in 0.43.2)

M51 split the ReAct implementation and its tests by change concern, without changing runtime behavior, public import paths, prompts, schemas or serialized events. The actual module map and state-lifetime decisions are in [architecture.md](architecture.md#react-modules-and-session-workspace-execution-m51m52). The read-set measurement is UTF-8 bytes from the same file-size method before and after; shared loop code and test fixtures are included.

| Representative change | Before | After (all required files) | Reduction |
|---|---:|---:|---:|
| Prompt assembly and reminder tests | `react/mod.rs`: 145,692 bytes | `react/mod.rs`, `prompt.rs`, `tests/mod.rs`, `tests/prompt.rs`, `tests/common.rs`: 43,170 bytes | 70.4% |
| Provider streaming/retry tests | `react/mod.rs`: 145,692 bytes | `react/mod.rs`, `model_call.rs`, `tests/mod.rs`, `tests/model_calls.rs`, `tests/common.rs`: 47,307 bytes | 67.5% |
| Event/persistence tests | `react/mod.rs`: 145,692 bytes | `react/mod.rs`, `recording.rs`, `tests/mod.rs`, `tests/recording.rs`, `tests/common.rs`: 46,898 bytes | 67.8% |

The measurements use the complete `react/mod.rs` as the pre-extraction read set and the current loop, concern module, test index, focused test file and shared fixtures afterward. These three representative sets all improved; no file-count or line-count proxy is used. Existing focused tests remain under `tests/` by concern (`ask`, `checks`, `parallel`, `steering`, `turns`, in addition to the measured sets). `cargo fmt --check`, all-target/all-feature Clippy and the full test suite are required release checks.

### Shipped: correct ACP workspace scope (M52 in 0.43.3)

M52 is independent of M51. Its code map and implementation boundaries are in [architecture.md](architecture.md#react-modules-and-session-workspace-execution-m51m52).

`session/new.cwd` is canonicalized and captured in an immutable per-session execution scope. Relative reads/searches and writes resolve there; writes are checked only against that session's validated roots; foreground and background processes capture its CWD, sandbox settings, environment allowlist and job manager. Per-project exec-policy rules are loaded for that session without mutating launch-global rules. Child `inherit`, `share` and `branch` workspaces are explicitly rebound. Project config loading remains at startup, as before; M52 does not add per-session config reload.

Regression coverage: `acp_session_cwd_controls_tools` exercises real read/write/edit/delete/foreground-run tools using a mock provider; `acp_background_run_uses_session_scope` covers background process CWD and per-session job lookup; `acp_sessions_keep_independent_roots` interleaves separate live sessions; `acp_denied_write_does_not_change_session_workspace` exercises denial through the ACP approval policy. `acp_session_scope_fails_closed`, `session_scopes_keep_roots_and_relative_paths_independent` and `child_scope_rebinds_base_without_inheriting_parent_workspace` cover invalid roots and isolation. FR-13, FR-19, FR-48 and FR-50 now map to these tests. No visual change or new event was introduced.

### Shipped: per-model reasoning levels (M53 in 0.44.0)

Requirement: [FR-83](design/product-spec.md); UI: [tui-design §5.12a](design/tui-design.md); code map: [architecture.md: reasoning levels](architecture.md#per-model-reasoning-levels-m53).

`ReasoningLevel` is an opaque string. Capability lists resolve in priority order from `[models."<id>"].reasoning_levels`, the selected provider's `reasoning_levels`, then a conservative bundled model-family table; unknown models have no guessed levels. `default` always means omit the reasoning parameter. Config and `--reasoning` validation fail with the accepted choices instead of silently ignoring unsupported legacy config values.

The level applies from the next model call and remains session-only. `/model` preserves a selection only when the new model supports it; otherwise it resets to `default` and logs the change. OpenAI-compatible providers can configure a nested `reasoning_body` template; absent a template, requests use top-level `reasoning_effort`, except OpenRouter URLs, which use `reasoning.effort`. The TUI exposes `/thinking`; `--reasoning`, RPC/WebSocket `set_reasoning`, and `status.reasoning` provide the corresponding non-TUI surfaces.

Regression coverage includes capability-source priority, config and CLI validation, template validation/substitution, OpenAI-compatible request shapes, picker rendering/selection and session-level/model-switch behavior. Existing configuration using `reasoning = "low|medium|high"` remains valid only when the selected model declares that level; unsupported values now fail explicitly.

### Shipped: capabilities from the provider's model listing (M54 in 0.45.0)

Requirement: [FR-84](design/product-spec.md); code map: [architecture.md: listing capabilities](architecture.md#capabilities-from-the-model-listing-m54).

Model listings now retain context/output limits, tool/vision/reasoning support, prices and chat-model type where the provider supplies them. Built-in provider shapes and common OpenAI-compatible aliases are parsed; `listing_fields` maps gateway-specific response paths. Untrusted values are validated, non-chat entries are excluded, and listing metadata layers above the catalog and below explicit configuration. Missing context size or tool support still fails closed with the exact `[models."<id>"]` key needed to declare it.

Listings are cached by normalized provider base URL (never API key), refreshed in the background when stale, and fetched once with a five-second bound only when the selected model needs uncached capabilities. Setup and `/model` refresh the same cache from their existing requests. Listing prices override catalog prices per provider/model and remain below explicit `[models."<id>"]` rates. No dependency, event or UI element was added.

### Shipped: data-driven model tiers (M56 in 0.49.0)

Requirements: [FR-23](design/product-spec.md), [FR-30](design/product-spec.md), [FR-66](design/product-spec.md); code map: [architecture.md: model tiers](architecture.md).

Tiers come from each model's coding percentile across models.dev's per-model benchmarks, not from names or fixed price cutoffs, so they follow the field as it moves. A model without a rank is offered the tier picker once, and `/model` now reloads the new model's tier and prompt. Thinking replay follows the thinking capability and window size, and failed edits count toward the learned downgrade. The listing price bug where a `$0` rate hid the catalog price is fixed in the same change.

### Shipped: proactive clarification (M55 in 0.48.0)

Requirement: [FR-85](design/product-spec.md); code map: [architecture.md: proactive clarification](architecture.md#proactive-clarification-m55).

The model now detects ambiguity in user requests and uses the built-in `ask` tool to clarify before acting, rather than guessing and iterating. This builds on the M42 `ask` tool infrastructure.

**System prompt guidance**: The system prompt includes explicit instructions for when to ask:
- When a requirement has multiple valid interpretations (e.g., "should this work for X or Y?")
- When a user-facing label/name is needed but not specified
- When a config choice affects behavior and the user hasn't expressed a preference
- When the model would otherwise need to make an assumption about intent

**Ambiguity heuristics**: Before executing a tool call or making a design decision, the model evaluates:
- Are there multiple reasonable ways to interpret this request?
- Would a wrong guess require significant rework?
- Is the missing information something the user can easily provide?

If yes to all three, the model formulates a focused question using `ask` with 2-4 options plus "Other…" and free text.

**Calibration to avoid over-asking**:
- Questions are only triggered for *actionable* ambiguities (where the answer changes the outcome)
- Maximum 1 clarification per turn unless the user's answer introduces new ambiguity
- The model prefers concrete options over open-ended questions
- A "don't ask again for this session" option is offered for repeated patterns

**Integration tests**:
- `proactive_clarification::provider_label_ambiguity` — model asks for label when setting up a custom OpenAI-compatible provider
- `proactive_clarification::multiple_provider_same_model` — model asks which provider when user says "use gpt-4" with multiple providers configured
- `proactive_clarification::no_overask_on_clear_request` — model does not ask when intent is unambiguous
- `proactive_clarification::calibration_session_memory` — model remembers user's preference within a session

Headless/RPC parity: `question`/`answer` events work identically; the model can ask in any mode. The TUI question card (M42) renders the options. No new event types or UI elements.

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
