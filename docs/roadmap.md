# Roadmap

Where okeanos is, how work is organized, and what is next. For the full release history see [CHANGELOG.md](../CHANGELOG.md); for requirements see [design/product-spec.md](design/product-spec.md).

**Current version:** `0.29.0` (pre-1.0: any minor release may contain breaking changes).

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

## Next

Planned conversation-pane content, in suggested order. The gap today: the pane renders user and assistant messages, tool calls and results (arguments as JSON, output cut at 30 lines), and nothing else. Thoughts, edits as diffs, questions to the user and error/interruption/compaction notices are missing. Each milestone follows the usual rules: update `tui-design.md` (and `product-spec.md` with new `FR-*`, each mapped to a test) in the same change, keep headless/RPC event parity (tui-design §7), and finish with `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings` and `cargo test`. Visual changes need design review (AGENTS.md): settle the open questions below before coding.

### M40: file edits as diffs

**Today.** `edit`, `write` and `delete` calls show their JSON arguments when expanded (`ConversationPane::render_tool_call`); the approval modal shows arguments cut at 200 characters (`approval_modal.rs`); results are plain text.

**Scope.**
- A side-effect-free preview of what a call would change, reusing the existing preflight (`apply_diff_with_validation`, the `str_replace` matcher, whole-file replacement in `src/tool/builtin/edit.rs`; create/overwrite in `write.rs`; removal in `delete.rs`). It returns path, old and new content or a unified diff, or the preflight error. Pure Rust: generating diffs for whole-file and `str_replace` edits needs a small diff crate (e.g. `similar`); update the dependency rules in `architecture.md`.
- `ApprovalRequest` gains an optional `diff` (unified) so the TUI, headless and RPC all show it; the field is optional and absent for other tools.
- Conversation: a collapsed edit row shows the path and `+N −M`; expanded, it shows the hunks with line numbers. Added/removed lines carry `+`/`-` prefixes as well as color (never color-only), wrap with a hanging indent (`wrap_line`) and are truncated to a cap with a "… N more" row that expands on click. Same rendering in the approval modal, in a scrollable region that replaces the argument preview for these tools.
- Theme tokens for added/removed lines in `assets/themes/dark.toml` and `light.toml`; extend the contrast table in `tui-design.md` §2 and keep the WCAG audit passing.

**Acceptance.** For every edit format the previewed result equals the file after the tool executes. A preflight failure is shown as an error, never a blank diff. Golden frames at 80×24 and 120×40. The approval event carries the diff in headless/RPC output.

**Open questions.** Inline (`+`/`-`) versus side-by-side at 120+ columns. Whether `delete` shows the removed content or just the path and size.

### M41: thinking blocks

**Today.** `Event::Thinking` and `Message.thinking` exist (thinking is captured apart from visible output and only replayed into context for large-context frontier models), but `ConversationPane` ignores both.

**Scope.**
- A muted, italic "thinking" block above the assistant text. Collapsed by default to a single row (`▶ thinking · N words`); click or `Enter` expands it. While the model is thinking, the typing indicator says "thinking…" and the block streams.
- `[ui] show_thinking = "collapsed" | "expanded" | "hidden"` (default `collapsed`). `hidden` renders nothing.
- No change to context handling or cost accounting; resumed sessions rebuild blocks from `Message.thinking` in the session log.

**Acceptance.** Thinking never counts as visible output or enters the UI-only path into the model context. All three modes covered by tests, including wrapping and a resumed session. Headless/RPC output is unchanged.

**Open questions.** Whether `Event::Thinking` carries deltas or full blocks for each provider (check `src/model/*`), and how to show providers that only report a summary.

### M42: questions to the user

**Today.** There is no way for the model to ask. The only interactive prompt is the approval modal (allow/deny).

**Scope.**
- A built-in `ask` tool: `question`, optional `options` (2–8 items with `label` and optional `description`), `allow_free_text` (default true when there are no options). It is read-only (no approval) and registered through `tool::builtin_registry` only, for tiers that can use it (frontier and medium; the small tier keeps its minimal set). Arguments are validated against the schema before execution like every tool.
- New shared events `Question` and `Answer`, mirroring `ApprovalRequest`/`Approval`: the ReAct loop pauses until an `Answer` arrives. RPC and WebSocket gain the matching request/response. Headless modes: `--approval auto|deny` return a structured "no user available" result so the model proceeds on its best assumption; `prompt` reads the answer from stdin JSON.
- TUI: a question card as an overlay between the modals and the palette. `↑`/`↓` or number keys `1`–`9` choose, `Enter` confirms, a click selects, and an "Other…" row opens a text field (also used when there are no options). `Esc`/`Ctrl+C` cancels, which returns a `cancelled` tool result. Once answered the card collapses in the conversation to `asked: <question> → <answer>`.
- Sub-agent questions bubble up to the parent like approvals (M27).

**Acceptance.** Mock-provider test: the model asks, receives the answer and continues. Cancellation, timeout-free pause, headless parity, and `--resume` re-rendering of question and answer from the session log. Golden frames at 80×24 and 120×40.

**Open questions.** Multi-select support. Whether the composer stays usable while a question is open. Needs design review (new overlay).

### M43: inline notices

**Today.** `Event::Error`, `Interrupted`, `Compaction` and the retry flag on `ModelCall` have no handler in the conversation pane; only info logs reach the Logs panel. Verify which of them also surface elsewhere before starting.

**Scope.** A muted, single-row notice kind in the conversation, with a glyph and text (never color-only):
- `✗` error with its code and an actionable message (including the context-cap error; nothing truncated silently).
- `⚠` context warning at ~10–15% remaining context.
- `⟳` retry `n/m` with the reason.
- `■` "Turn cancelled" for interruptions.
- `⇄` compaction: "Compacted 82k → 14k tokens (N messages summarized)" (labelled as an estimate).
- Sub-agent completion or failure, with a pointer to FleetView.
The Logs panel keeps the verbose detail.

**Acceptance.** One test per event. Notices wrap like messages. Resuming a session re-renders them from the logged events. No new events needed.

**Open questions.** Whether consecutive retries collapse into one updating row.

Suggested order: M40 first (it introduces the shared diff rendering and theme tokens), then M41 and M43 (small and independent), then M42 (largest: new tool, events and RPC surface). Each can ship as its own minor version or share one.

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
