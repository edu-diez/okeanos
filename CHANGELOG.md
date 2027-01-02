# Changelog

All notable changes to okeanos are documented here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/). While the version is `0.x`, any minor release may contain breaking changes.

Milestone-level detail (scope, acceptance criteria) lives in [docs/roadmap.md](docs/roadmap.md).

## [Unreleased]

### Fixed
- Questions in the input composer now show their options and answer field, accept keyboard and mouse selection, and keep the unsent prompt intact.

## [0.54.2]

### Fixed
- `@path` prompt attachments now apply the same credential-file protection as `read`, so a protected file such as `.env` is never attached to a model request.
- Diff edits whose hunk bodies do not match their declared line counts, that overlap, or that have malformed headers are rejected instead of deleting unchecked lines or crashing the tool.
- `read` in a session rooted outside the process working directory now records the file it actually read, so a later `edit` detects external changes made in between.
- File reads refuse devices, FIFOs and other non-regular files and enforce the size cap while reading.
- Provider streams fail with a clear error when one SSE line exceeds 16 MiB or a response exceeds 256 MiB, before any incomplete tool call can run.
- `grep` skips files over the read size cap, shortens very long result lines and stops collecting once 1 MiB of results is gathered.
- ACP skips oversized input messages, disconnects a client that stops reading output, and on shutdown cancels and waits for all sessions together under one deadline.
- Post-edit verification captures output with the same bounds as `run` and kills processes the command started when it times out.
- Config values containing non-ASCII text (for example a path with `é`) are no longer corrupted by secret substitution.
- Edit and write previews render their diff off the async runtime and never build the full text of a huge diff.
- After an adaptive tier downgrade, `edit` keeps writing in the session's workspace (ACP session or TUI worktree) instead of the launch directory.
- `cmd`, PowerShell and unanalysable `sh -c` command lines can no longer hide a command covered by a `run:<pattern>` deny or ask rule: they are denied, or always ask, while such a rule exists.
- Allow rules and allow-always grants for a command name (`run:cargo test`) no longer cover an executable named by path (`./cargo test`).
- Absolute-path permission rules now match relative paths as the tools resolve them in an ACP session or worktree, not against the process working directory.
- Project `AGENTS.md`/`CLAUDE.md` and `MEMORY.md` files that are symlinks leading outside the project are no longer loaded into the prompt.
- Post-edit verification commands no longer inherit secret-looking environment variables.
- `read`, `write` and `edit` re-check the file actually opened or created, so a path swapped for a link after the permission check cannot redirect them.
- On Windows, `run` and verification children join their Job Object before they start running, and a child that cannot be contained is not run.
- When an ACP client disconnects, queued prompts are discarded instead of starting new turns.

## [0.54.1]

### Fixed
- The one-time background Git fetch question now depends on being inside a Git repository, not on having a `[git]` config section. Explicit answers, including "Don't ask again", are remembered; the question waits for other dialogs and running turns to finish.
- Sub-agent output, thinking, activity and status no longer mix into the parent transcript or resume history. FleetView shows child activity separately and exposes completed reports.
- Parent answers are withheld until outstanding background-agent reports have been collected and incorporated, preventing a premature answer followed by a second answer.
- Clicking a FleetView agent opens a large read-only report viewer instead of expanding long reports in the sidebar. Reports support scrolling, Markdown/plain-text rendering, live completion updates and `Esc` to close; the sidebar stays compact and agents no longer disappear.

## [0.54.0]

### Added
- **Close tabs with the mouse**: Each tab in the wide tab strip now shows a `×` close button, and middle-clicking any tab closes it. Closing a tab still prompts for confirmation, and `Ctrl+W` closes the current tab.

### Changed
- **TUI**: Group mixed tool activity between model messages into one expandable row, including calls across empty assistant turns.
- **TUI**: Keep a blank row between the conversation and the input composer so the latest response has breathing room.
- The context breakdown popup now shows one tool-schema total, detailed per-tool and instruction estimates, and clearer context usage without the unrelated model tier.
- The configured-provider view now uses friendly provider names instead of TOML section headers and wraps the selected provider's base URL so it can be read in full.

### Fixed
- `okeanos init` and the quick-start config now use named providers and provider-qualified model IDs; legacy `[provider]` files fail with migration guidance instead of silently selecting a mock model.
- Persisted model switches clear the previous model's reasoning, capabilities and limits, preserve per-model overrides and secrets, and report save failures.
- Provider management now supports keyboard/mouse selection and scrolling in every tab. Removing a provider refreshes all tabs and cancels turns using it before another prompt can run.
- Headless/RPC resume now reports the current session log's ID, preserving access to continued work.
- Clicks outside session-dialog option bounds no longer confirm an action.
- Windows debug builds no longer overflow the main-thread stack before CLI commands run.
- Windows `Ctrl+V` in provider setup no longer pastes API keys twice when the terminal also delivers the pasted text. `Shift+Insert` and right-click clipboard paste remain available.
- Provider setup now saves the provider-qualified model selection, so the first prompt uses the configured provider without reopening the model picker and the status bar can show the provider's display name immediately.
- Authentication errors now explain that the provider rejected the API key and advise checking the key and base URL; a public model listing does not validate credentials.

## [0.53.0]

### Added
- **Concurrent TUI tabs**: Create independent sessions with `Ctrl+N`, switch with `Ctrl+Tab` or `/tabs`, and close with `Ctrl+W`. Background turns continue running, with per-tab attention indicators. New Git tabs default to persistent isolated worktrees; shared workspaces require confirmation, and changes are never automatically committed or removed.
- **Background `git fetch`**: When `[git] auto_fetch = true` and the project root is a git repository, okeanos periodically runs `git fetch` from each configured remote (default every 5 minutes) so remote-tracking refs and the branch label stay current during a session. Fetches are best-effort: failures are logged and never surface to the user. Controlled by `[git] auto_fetch`, `refresh_secs` and `timeout_secs`.
- **Remove providers with `/provider`**: In the Configured Providers view (`v` on the provider step), press `d` or `Delete` on a highlighted provider to remove its `[providers.<name>]` section from the user config. The file is backed up to `config.toml.bak` before writing, and the list reloads so the model picker and status bar pick up the change.

### Fixed
- Switching TUI tabs now redraws the screen correctly instead of leaving missing characters or stale content.
- Isolated tabs show the project name and current branch instead of repeating the session ID as the folder name.

## [0.52.0]

### Changed
- **Git snapshots auto-enabled in git repos**: Snapshots (for `/undo` and `/redo`) are now automatically enabled when the project root contains a `.git` directory. They can still be explicitly controlled via `[snapshots] enabled = true/false` in config or the `--snapshots` CLI flag. When snapshots are disabled, `/undo` and `/redo` no longer appear in the command palette.
- The model asks before it guesses on an ambiguous request: the mid and frontier prompts, the `ask` tool description and plan mode now say to call `ask` when a request has several valid product or design interpretations, before it creates todos or edits files, and to use `ask` instead of listing options in plain text.
- The `ask` tool offers "Other…" by default, even when `options` are given. Set `allow_free_text: false` to accept only the listed options.
- Question-card option descriptions wrap under the label instead of being cut with `…`.
- **TUI**: Activity grouping now collapses consecutive `edit`/`write`/`delete` into `Edited` and consecutive `run` into `Ran` (same expand/collapse UX as `Explored` for `read`/`grep`/`glob`), including across empty assistant turns. Prior thinking on successful Explore/Edit/Run turns is hidden once the next assistant message arrives, so the feed no longer alternates `thinking → one tool` for edits and commands.

### Fixed
- **TUI**: `Ctrl+V` image paste on Windows no longer needs two presses, and no longer doubles pasted text. Paste runs on key-up (after Windows Terminal releases the clipboard), prefers an image when both text and image are present, and for `Ctrl+V` attaches images only so the terminal's text injection is not duplicated. `Shift+Insert` and right-click still paste text or image.
- **TUI**: Backspace/Delete removes a whole `[Image N]` marker (and its attachment) in one step instead of character by character.

## [0.51.0]

### Added
- `/sessions` (command palette or prompt) lists this project's earlier sessions, newest first, with their age and first prompt, and restores the one you pick into the running TUI: the conversation, todo list and panes are replaced, and a new session log starts, as with `--resume`. Your model, tools, `/undo` snapshots and cost total are kept. Messages that no longer fit the context window are left out with a warning. It is available when no turn is running. The RPC `list_sessions` result gains a `preview` field with each session's first prompt.
- The conversation pane supports text selection: hold the left button and drag across messages (it scrolls when dragged past the top or bottom edge), then right-click to copy the selection to the clipboard. A plain click still selects a message or toggles a tool, thinking or group header.

### Changed
- Resuming a session (`--resume`, RPC, and `/sessions`) now starts a new log that begins with a copy of the resumed session's events, so every session log stands alone. Before, a resumed session's log held only what happened after the resume, so resuming it again lost the earlier conversation. The resumed log is not modified.
- Sessions are no longer written into the project folder. They go to the user data directory (`<data dir>/okeanos/sessions/<project>-<hash>/`, for example `%APPDATA%\okeanos\sessions` on Windows or `~/.local/share/okeanos/sessions` on Linux), one folder per project, so `git status` stays clean without a `.gitignore` entry. Set `OKEANOS_SESSIONS_DIR` to choose another base folder. Sessions already in `<project>/.okeanos/sessions/` are still listed and resume; new ones are written only to the new location. `okeanos sessions`, `okeanos doctor` and the eval suite report the new location.
- **TUI revamp (M57)**: a minimal look. New ocean-blue accent on a deeper canvas, with tinted surfaces instead of boxes. The conversation has no frame or title: user messages are a tinted block with an accent `▌` bar, assistant turns start with `●`, and the selected message is marked by a thin `▎` gutter. The prompt box has rounded corners, a `›` prompt and its key hints in the bottom border; its top border names the project folder and the current git branch (`okeanos · ⎇ main`), which updates within a couple of seconds of a checkout. The header shows a connection dot and a `≡ sidebar` chip, which replaces the vertical `SIDEBAR` strip. The status bar groups its fields with more space and adds a five-cell context meter at 100+ columns. Markdown headings are bold without `#` markers and code blocks get a full-width tint.
- Every overlay (approval, command palette, provider setup, model, thinking and tier pickers, question card, welcome, status-bar popups) uses one rounded frame with its hint in the bottom border, dims the screen behind it instead of blanking it, and marks the selected row the same way. Command palette descriptions line up in one column and end with `…` when they do not fit. The sidebar sections have headings instead of boxes; todo rows drop the `done`/`pending` chip (the checkbox already says it) and end long titles with `…` instead of cutting them off.
- Theme files gain `surface`, `selection`, `faint` and `accent` colors and a `[frames] style` (`rounded`, `single`, `double` or `ascii`); older theme files still load. Code highlighting follows the light or dark theme.

## [0.50.0]

### Changed
- Building from source needs Rust 1.91 or newer (now declared as `rust-version`). A build with all features compiles about 395 crates instead of 530, with half as many duplicate versions; `cargo deny check` in CI keeps C crates, incompatible licences and non-crates.io sources out of the tree.
- Rotated session-log segments are compressed as gzip (`.jsonl.gz`). zstd compression is removed because it linked C code; `rotation.compression = "zstd"`, `rotation.zstd_level` and `rotation.zstd_long_distance_matching` are still accepted but deprecated, log a warning at startup, and write gzip. A `.jsonl.zst` segment is no longer read: `--resume` stops with an error that says how to decompress it. No earlier release compressed rotated segments (see Fixed), so none should exist.
- HTTPS certificates are verified by the operating system's verifier on Windows and macOS (the same trust store and enterprise CAs as the browser), and against the system store plus Mozilla's bundled roots on Linux. Before, okeanos checked the system and bundled root lists itself. Model providers, `web_fetch`, the model catalog and MCP servers now share one HTTP stack (reqwest 0.13).

### Removed
- Unused dependencies and the no-op `simd-json` and `mock-provider` Cargo features.

### Fixed
- Session-log rotation no longer loses history: every rotation after the first renamed the active log onto `.1.jsonl`, replacing the previous rotated segment. Segments are now numbered `.1`, `.2`, `.3`… and `--resume` replays them oldest first, with the active segment last (before, its events came first).
- Rotated segments are compressed on the next background pass. Before, the worker skipped every rotated segment and also waited until it was `max_age_days` old and at least 1 MB, so nothing was compressed. Cleanup (`keep_rotated_segments`, `max_age_days`) now also covers uncompressed segments and runs when `compress_after_rotation = false`.

## [0.49.0]

### Added
- **Model tiers from coding benchmarks (M56)**: `okeanos models update` also downloads models.dev's per-model benchmark results and ranks each catalog model by its mean percentile across the coding benchmarks (Terminal-Bench, SWE-Bench, DeepSWE, CursorBench, Aider Polyglot and others). A model at or above the 60th percentile with a 128k+ window is Frontier; below the 15th is Small; otherwise Mid. Price no longer decides a tier once a rank exists. `okeanos models show` prints the rank.
- **Catalog**: Models from other labs in models.dev's benchmark listing (NVIDIA, Meta and others) join the catalog with their coding rank, so they are classified by benchmark instead of as unknown. A model id with parameter-count tokens, such as `nemotron-3-ultra-550b-a55b`, also resolves from its short name (`nemotron-3-ultra`) when that name is unambiguous.
- **TUI**: A model whose tier is only a guess (no benchmark rank) gets the tier picker once, with the guessed tier highlighted. Answering or dismissing it is remembered per model; `/tier` stays available.

### Changed
- `/model` reloads the new model's tier, prompt, tools and limits instead of keeping the previous model's tier. History and todos are kept.
- Thinking is replayed into context only when the model declares thinking and has a 128k+ window, not because of its tier.
- The learned-tier downgrade also counts edits that did not apply and the same failing call three times in a row.
- Frontier models use their declared output limit as the reply budget, bounded to half the context window, instead of an 8,192-token ceiling. Cut-off recovery still raises the budget when needed.
- The frontier system prompt states the goal and completion criteria and leaves planning, delegation and checking to the model: it checks the result once at the end, and the clarification guidance is shorter. The mid prompt is tightened the same way; the small prompt is unchanged.
- `okeanos eval --suite frontier` runs five harder multi-file tasks with traps that a blunt edit gets wrong. Each suite keeps its own baseline, and a plain run that replaces a baseline keeps the old one as `.bak` with a warning.
- Each `okeanos eval` task line reports the model replies cut off by the output limit.

### Fixed
- A `$0` gateway or proxy price in a provider listing no longer hides the catalog price.
- A model switch no longer keeps the previous model's tier (for example a Mid tier carried over to a Frontier model).
- Headless `run` no longer hangs after the agent finishes: the event loop ends when the loop task does, instead of waiting for a sender that stayed open.
- `okeanos eval` runs each task inside its fixture directory. Before, relative writes and `run` commands used the repository as their working directory.
- A tool call the policy or the user refused is not asked about again in the same turn. Before, an identical retry re-opened the approval prompt each time, so a denied `run` could wait out the approval timeout over and over; the model now gets the refusal back at once, and a third identical refusal stops the turn.
- `--root` sets the working directory. Relative paths and `run` commands resolve against the project root, which is also what the write checks use. Before, an unscoped `run` in headless mode used the directory okeanos was launched from.
- Shell redirections (`>`, `>>`) in `sh`, `bash`, `cmd` and PowerShell scripts are checked against the workspace roots. Before, `run` with `cmd /C "echo x > file"` could write outside them.
- RPC and WebSocket modes write the last events of a run to the session log before the session ends.
- ACP: closing stdin no longer hangs while a turn is waiting for an approval; the wait is capped at 10 seconds.
- `okeanos eval` closes the child process's stdin, so a task that waits for input cannot hang the run.

## [0.48.0]
### Added
- **M55: Proactive clarification** — the model detects ambiguity in user requests and uses the built-in `ask` tool to clarify before acting. Mid and frontier system prompts include guidance for when to ask (multiple interpretations, missing labels/names, config choices, assumptions about intent) and calibration to avoid over-asking (actionable ambiguities only, max one clarification per turn, concrete options preferred). Session memory (`clarification_memory`) remembers resolved user preferences to avoid re-asking identical non-generic questions within a session.
- **TUI**: Paste images from the clipboard into the input composer (`Ctrl+V`, `Shift+Insert`, or right-click). Pasted images are encoded as PNG (capped at 5 MiB), shown as inline `[Image N]` markers that stay synchronized when edited or deleted, and remain bound to their prompt when queued or recalled. Sending images to a non-vision model warns and strips them instead of failing at the provider.
- **TUI**: `/tier` command opens an interactive model tier picker (`auto`, `small`, `mid`, `frontier`). Choosing a tier saves or clears `[models."<id>"].tier` in the user's global `config.toml` (preserving `{env:VAR}`/`{file:path}` secrets), clears any learned tier override, and reloads the running session's prompt, tools, and generation settings live.
- **TUI**: Cross-message grouping collapses consecutive empty-content assistant turns of completed local read-only calls (`read`/`grep`/`glob`) into a single expandable `Explored` row, including across streamed thinking iterations.
- **Provider labels**: `[provider]` and `[providers.<name>]` support an optional `label` field for display in `/model`. Provider setup (`/provider`) prefills `OpenRouter` and `Ollama` and prompts for a label on custom OpenAI-compatible providers.
- **CLI**: `okeanos models listing <name> [--refresh]` inspects or refreshes a provider's cached model listing entry.

### Changed
- `max_iterations` is now optional and unset by default (no iteration limit); set it to cap iterations. `okeanos init` no longer writes `max_iterations = 50` (a config that has it keeps the limit).
- **TUI**: `Ctrl+Q` is now the only quit shortcut; `Ctrl+D` no longer exits. Key hints updated accordingly.
- **TUI**: Removed the unused "Custom command" entry from the command palette.

### Fixed
- **TUI**: The todo sidebar now updates live when todo items are added or completed (including completions from delegated sub-agents).
- **TUI**: `/model` lists models through the provider's `socks5_proxy`, as chat and provider setup already did. Previously the picker connected directly and failed with "could not connect" for proxied providers.
- **TUI**: Clicking the context summary (`~X (Y%)`) in the status bar no longer collides with the cost estimate (`~$X.XX`).
- **TUI**: The working spinner in the input composer stays visible when permission mode changes during a running turn, while in-turn errors remain visible.
- **Model metadata**: Provider listing cache lookup now prioritizes exact model ID matches (including `:variant` suffixes such as OpenRouter `:free`) before case-insensitive provider-prefix and base-model fallbacks, fixing context-window percentage and vision detection.

## [0.47.0]
### Added
- Provider setup now offers an optional per-provider SOCKS5 proxy field. It validates `socks5://` and `socks5h://` URLs, uses the setting when loading that provider's models, and saves it as `[provider] socks5_proxy`.
- Providers may set `socks5_proxy` (`socks5://` or `socks5h://`) independently for model chat, streaming, and model-list traffic. Explicit proxy-client build failures do not fall back to direct traffic; web fetch, MCP, OTLP, and catalog/discovery remain unaffected.
- Choose a thinking level without editing the config: provider setup shows a `Thinking` row on its confirm step (`←`/`→`) when the provider lists levels for the model, and `/model` opens the thinking picker after switching to such a model.
- The status bar shows the active conversation tier beside the model. `/context` explains whether it came from classification, config, a learned profile, an adaptive downgrade, or was retained after a model switch.
### Changed
- Model tiers are no longer guessed from a built-in list of model-family names. A model the catalog and provider list don't describe is classified from size hints in its id (such as `70b`) or starts at Mid. OpenAI models are treated as reasoning models when their capabilities declare thinking, not by name prefix.
- `/thinking` levels now come from the provider's model list (OpenRouter's `reasoning.supported_efforts`, Anthropic's `capabilities.effort`, or a gateway path in `listing_fields.reasoning_levels`) instead of a built-in table of model families, so new models work without an okeanos update. Providers that do not report levels (OpenAI, Gemini, most gateways) need `reasoning_levels` under `[models."<id>"]` or the provider.
- The ReAct config exposes `[fallback].enabled` and `[fallback].normalize_tool_calls` for controlled harness ablations; both remain enabled by default.
- `/permissions` replaces `/approve` and `/deny` in the TUI. Choose the session's permission mode from the palette or composer; individual decisions still use the approval dialog. The default remains manual approval for privileged tools.
- The welcome screen appears only on the first interactive launch, across projects. Prompt-driven and resumed launches skip it without consuming the introduction.
- Small-tier models now get the `write` tool, so they can create files directly instead of only through `edit`. Simpler fallback retries keep `write` too.
- The tier now only changes how okeanos talks to a model (short prompt, simpler `edit` schema, low temperature, reminders). Tools and budgets follow the context window: a Small-tier model with a window of 32k or more gets every tool (including `delete` and the background-job tools), the Mid output budget (4096 instead of 2048 tokens), larger tool results and memory. Only windows under 32k keep the minimal set.
- Cheap models with a context window of 128k or more are no longer forced into the Small tier by price alone; they start at Mid. Pin `tier = "small"` under `[models."<id>"]` to keep the old behaviour for a model.
- An automatic tier downgrade now lasts only for the session it happened in. It is remembered for later sessions only after it happens again in a second session; downgrades remembered by earlier versions count as one session.
### Fixed
- Search-heavy ReAct turns no longer retain every prior thinking row: after a successful `read`, `grep` or `glob`, starting the next otherwise empty inspection iteration hides the prior reasoning while keeping each tool call independently visible and expandable.
- Expanding a successful file-change call now keeps its tool result output below the diff instead of suppressing it.
- Saving provider setup now applies the selected model's tier and harness settings immediately, matching a fresh launch without losing conversation history or todos.
- `run` accepts every common way a model phrases a command: a command line (`"ls -la"`, `"git commit -m \"msg\""`), a list (`["ls", "-la"]`), or `args` as a string. Pipes, `&&`, redirects and builtins such as `cd` run through an explicit `sh -c` (`cmd /C` on Windows). Tool names and argument keys from other agents (`bash`, `execute_command`, `write_file`, `cmd`, `file_path`, `old_string`, ...) are mapped to okeanos's own. The approval prompt always shows the exact command that runs, and deny rules still see inside shell scripts. On Unix, `run` children have no controlling terminal, so interactive programs (curses games, pagers, password prompts) fail fast instead of drawing over or hanging on the TUI's terminal. `run` results now state a non-zero exit code or an empty result, so a silent command is no longer mistaken for one that never ran.
- Tool calls whose arguments are not valid JSON (often large file contents with raw newlines or `\'` escapes) are repaired when only string escaping is wrong; otherwise the model sees the JSON error instead of a misleading "missing required fields" message. When a provider drops a field from a call, the error says the field never arrived and asks for a smaller or simpler form instead of the same call.
- Invalid native tool calls and command spawn failures now get a bounded simpler retry with reduced native schemas, rather than only text-format calls receiving fallback. Repeated invalid calls keep the corrective schema error, and an unavailable `write` tool points to the active `edit` format.
- Text-only model requests no longer serialize tool results with an invalid provider `tool` role. Reduced fallback prompts retain the active task and compact project context; background-job polling gets a larger bounded stall window that resets on progress, and harness nudges no longer count against learned tier scoring.
- Capped `read` results now direct models to page with `offset` and `limit`. `okeanos models reset-tier <MODEL>` clears an individual learned model tier without affecting explicit configuration.
- Replies cut off by the output-token limit no longer loop until the iteration limit or run with partial arguments. Cut-off tool calls are rejected without execution, the model is told to work in smaller steps, the output budget is raised when the model allows it, and repeated cut-offs stop with an error explaining how to raise the limit. Empty replies get one nudge instead of silently ending the turn.
- `edit` with an empty `old_str` now creates a file or appends to it, so every model can write long files in parts.
- Model requests now include the host OS and execution directory, and Windows `run` guidance uses Windows commands. Text-only models retain argument instructions and receive reduced tool schemas plus validation feedback on fallback, rather than retrying without that guidance.
- A saved model with missing capability metadata no longer blocks interactive startup. The model picker opens so you can choose a replacement without deleting your configuration; requests remain blocked until a usable model is selected.
- The configured welcome screen now responds to any key as its hint promises, rather than only Escape.
- The sidebar is collapsed by default on wide terminals and can be opened with the right-edge tab or `/sidebar`; `/context` now opens the detailed context popup, also available by clicking the status-bar estimate.

## [0.46.0]
### Changed
- The status bar shows the active model before the first prompt, followed by estimated context usage and cost without labels. Context includes a percentage and cost uses two decimal places. Default permissions are hidden, and the MCP chip opens an enabled-server details popup (also available with `/mcp`).
- The TUI hides the sidebar on narrow/minimum screens and keeps a slim, non-overlapping right rail on wider screens, including short terminals.
- Consecutive read/grep/glob calls collapse into expandable activity groups with running/failure counts. Conversation and sidebar text use regular weight, role labels no longer have filled backgrounds, and only the pointer's current conversation row is highlighted.
- The conversation shows `[assistant]` once per response instead of repeating it between thinking, tool calls, and answer text.
### Fixed
- `run` now teaches models to pass executable names and arguments separately, and returns corrective examples for not-found errors instead of leaving models to repeat full command lines as executable names. Shell execution remains explicit and approval-gated.
- Conversation roles have separate bracketed headers and consistently indented bodies. Markdown renders during streaming and in default builds, with readable tables, complete bullet/numbered lists, paragraph spacing and inline code without literal backticks. Source links expose each destination instead of ambiguous label-only underlines.
- Conversation content no longer renders underneath the todos, FleetView and logs panels.
- Provider setup fields show a visible, horizontally scrolling cursor and support cursor-key editing, full-key Ctrl+V/Shift+Insert paste and right-click paste.
- Model selection and the status bar use provider-reported display names across provider families, falling back to IDs when no name is supplied. Filtering still accepts IDs, and API requests/configuration keep the original IDs.
- Model list rows with duplicate display names on the same provider append the model ID in parentheses so aliases can be distinguished.

## [0.45.0]
### Added
- M54: model listings retain provider-reported capabilities and prices, with configurable field paths for OpenAI-compatible gateways. `/model` can switch to models described by their listing, and missing context/tool capabilities fail closed. Provider listings are cached per base URL with background refresh and a bounded startup fetch when required.

## [0.44.0]
### Added
- M53: per-model reasoning levels are opaque strings declared per model/provider or supplied by the conservative built-in model-family table. Choose a level for the session with `--reasoning`, `/thinking`, or RPC/WebSocket `set_reasoning`; `default` sends no reasoning parameter. The current level appears in status events and the TUI status bar. OpenAI-compatible providers can configure `reasoning_body` with a `{level}` placeholder; otherwise requests use top-level `reasoning_effort`, except OpenRouter URLs, which retain `reasoning.effort`.
### Changed
- Unsupported `[model] reasoning` values now fail with the accepted levels instead of being silently ignored.

## [0.43.3]
### Fixed
- M52: ACP sessions now use their `session/new.cwd` for relative file access and child-process CWD. Writable roots, sandbox policy, environment allowlist, exec-policy rules and background jobs are captured per session, so concurrent sessions cannot replace one another's execution scope. Invalid session directories and extra writable roots fail closed; sub-agent workspace modes rebind tools to their selected workspace.

## [0.43.2]
### Changed
- M51: split the ReAct loop's setup, prompt construction, model calls, text-tool adaptation, recording and tests into concern-oriented modules. No runtime behavior or public API paths changed.

## [0.43.1]
### Fixed
- The status bar now shows an estimated session cost by default. Before, the estimate only existed when a `[cost]` limit was configured, so otherwise it stayed at `$0.0000` however many tokens were used. Limits in `[cost]` are unchanged and remain opt-in. Spend is priced once per model call from provider-reported usage (tool arguments and results are already part of the next call's prompt, so they are no longer priced a second time). A model with no known price estimates $0 and logs one warning naming the `[models."<id>"]` `input_per_million`/`output_per_million` keys to set. Unknown pricing blocks tool calls only when `session_cap_usd` is set. Switching models with `/model` re-prices later usage and keeps spend so far.

## [0.43.0]
### Added
- Install with `npm install -g okeanos`: npm selects the matching prebuilt platform package, without a compiler or install script. Tagged releases publish the packages to npm after the GitHub Release succeeds.

## [0.42.0]
### Added
- M50: mid/frontier models can use the `web_fetch` Network tool to retrieve readable HTTP(S) pages. Redirects require policy permission for every destination; DNS results are pinned, private/special-use addresses are blocked unless explicitly allowed, and proxy environment settings are ignored. Responses have a 1 MiB cap and 20-second total timeout, HTML is converted to readable text, and fetched content is labelled untrusted. No cache or new TUI/RPC surface.

## [0.41.0]
### Added
- M49: trusted-project `[[checks]]` commands run after a turn changes matching files and stops. Checks use the regular `run` permission, approval, sandbox, environment-scrubbing and interruptible process path; passing runs add nothing to context, while bounded failure tails make the model continue for up to three rounds. Rust, TypeScript and Python recipes are included as commented `okeanos init` examples; checks are off by default.

## [0.40.0]
### Added
- M48: `read` accepts `outline: true` to list line-numbered declarations and Markdown headings before reading large files. Supports Rust, Python, JavaScript/TypeScript, Go, Java, Kotlin, C#, C/C++ and Markdown using pure-Rust, line-based extraction. The outline shares `read`'s secret-file protection, cache invalidation and output cap; unsupported, binary, invalid UTF-8 and oversized files return clear errors.

## [0.39.0]
### Added
- M47: cache-aware cost estimates price cached reads and writes at catalog rates or user `[models."<id>"]` overrides. Missing cache rates use the plain input rate with a warning. Session caps and per-turn warnings include cache-aware estimates; the TUI status line shows cumulative cached input tokens, and headless/RPC `status` includes `cache_read_tokens`.

## [0.38.0]
### Added
- M46: `/context` reports the estimated next model request in the TUI log tail: total/cap share, system prompt, conversation history, total and per-tool schemas, and per-file instructions (including truncation), memory index and skills index. JSON-RPC and WebSocket RPC expose the same live breakdown through `context`. Component rows are included in the system-prompt total; text-tool schemas aren't double-counted. Counts are estimates.
- Per-tier regression budgets keep the bundled prompt below 1,000 tokens and pin the built-in tool-schema costs to measured baselines.

## [0.37.0]
### Added
- Steering (M45): `Enter` while the agent works now sends your message to the running agent. It reads it at its next step (after the model call or tool calls in progress finish, never between a tool call and its result) and answers it; the turn is not interrupted and a reply never ends the turn while a message waits. Until it is read, the message shows as a muted `steering` row and `N steering` in the hint row; afterwards it is a `user` message marked `steered`, also after `--resume`. A message the turn did not pick up (it ended or was cancelled first) goes to the front of the queue instead of being lost.
- New `extras.steered` marker on user `message` events and in the session log (old logs are unchanged), and an RPC/WebSocket `steer` method (`message`) that returns `{"steered": true}` or `{"steered": false, "error": …}`.
### Changed
- `Alt+Enter` during a turn queues the prompt for after the turn (what `Enter` did in 0.36.0). The hint row names both keys while you have a draft.
- Statistics no longer count a steering message as a new turn.
## [0.36.0]
### Added
- Draft and queue (M44): the prompt box stays editable while the agent works. `Enter` queues the prompt (up to 5) instead of sending it; queued prompts show in the conversation as muted `queued` rows and the hint row reads `Working… 1m 23s · 2 queued · Esc to cancel`. When the turn ends normally the oldest queued prompt is sent as a normal turn, one at a time. After a cancelled or failed turn the queue is kept but not sent: `Enter` on an empty box sends the next prompt, `↑` takes the newest back to edit it and `Esc` clears the queue.
### Changed
- `/model`, `/undo`, `/redo` and `/compact` typed during a turn now say `<command> is available when the turn ends.` instead of being blocked by a disabled prompt box. Pasting and clicking in the box work during a turn too.

## [0.35.1]
### Fixed
- Streamed answers no longer repeat: each model call streams into its own block, which the final message replaces, so text is not appended to the previous message and only the live block shows a cursor.
- `edit` with `old_str`/`new_str` and no `format` now does a string replace instead of failing with a missing `content` error.

## [0.35.0]
### Added
- The conversation scrolls by row: the wheel moves three rows a notch and `PgUp`/`PgDn` a page, even inside a message with many tool calls (it used to jump a whole message at a time, so a long run of tool calls scrolled in blocks of random size). A scrollbar sits on the right border while there is more to see; click the track to jump, or drag the thumb.
- Tool-call rows say what the call does instead of showing its id: `▶ ✓ grep "TODO" in src · 37ms`, `▶ ✗ run cargo test — error: no such command · 2.5s`. A call and its result share one row (there is no separate `(37ms)` row any more), and expanding it shows the arguments and the output. A running call shows an animated spinner and the newest lines of its output; cancelling or a failed turn stops the spinner of calls still waiting.
- The composer shows that the agent is working: `⠹ Working… 1m 23s · Esc to cancel` with an animated spinner (a static `…` with reduced motion) for as long as the turn runs.
### Changed
- The prompt box wraps long text at its edge and grows with it (up to 10 rows, then scrolls), instead of running off the box. `↑`/`↓`, `Home`/`End` and clicks follow the wrapped rows.
- A turn no longer stops after 300 seconds. `[context] max_elapsed_sec` is now optional and unset by default (no time limit); set it to cap a turn. `okeanos init` no longer writes `max_elapsed_sec = 300` (a config that has it keeps the limit).
- The Tool Calls panel is gone from the right rail: it repeated the conversation. The rail is now todos, FleetView and logs.

## [0.34.0]
### Added
- One-line installers that download the latest release binary, verify it against `SHA256SUMS.txt` and put it in your user directory: `scripts/install.sh` (Linux, macOS) and `scripts/install.ps1` (Windows, also adds the directory to your user `PATH`). Both accept `OKEANOS_VERSION` and `OKEANOS_INSTALL_DIR`.
- Releases now include a static Linux ARM64 binary (`okeanos-aarch64-unknown-linux-musl.tar.gz`), built on a native arm64 runner and supported by `install.sh`.

## [0.33.0]
### Added
- The model can ask you questions. New built-in `ask` tool (frontier and mid tiers; the small tier keeps its minimal set): `question`, optional `options` (2–8, each with a `label` and optional `description`) and `allow_free_text` (default: true without options, false with). It is read-only, needs no approval, and pauses the loop until you answer, with no timeout. The result tells the model whether you `answered`, `cancelled` (dismissed) or nobody was `unavailable`, so it can proceed on its best assumption.
- TUI question card: an overlay above the approval modal and below the command palette. `↑`/`↓`/`Tab` or `1`–`9` select, `Enter` confirms, a click selects (a second click on the selected row confirms) and the wheel moves the selection; an `Other…` row (or a question without options) opens a text field. `Esc` or `Ctrl+C` dismisses the question without cancelling the turn. Questions from concurrent sub-agents queue. Once resolved, the card collapses in the conversation to `? asked: <question> → <answer>` (`(cancelled)`, `(no user available)`), rebuilt from the session log on `--resume`.
- New `question` and `answer` events (the loop emits both and logs them). Headless: `--approval-policy auto|deny` resolve questions as `unavailable`; `prompt` prints the `question` JSON on stdout and reads an `answer` JSON line from stdin (`{"id": "...", "answer": "..."}` or `"option": <index>`; `"status": "cancelled"` dismisses), falling back to `unavailable` after `--approval-timeout-sec`. RPC and WebSocket RPC gain `answer` (`id` optional, `answer` or `option`, optional `status`) and `list_questions`; `auto`/`deny` answer `unavailable` there too.
- Sub-agents with `ask` in their tool set (the built-in `general` profile) bubble their questions up to the parent like approvals; read-only profiles don't get the tool, and sub-agents of a parent without an answer channel don't either.
### Changed
- **Breaking:** the JSON `type` of every event is now snake_case (`approval_request`, `tool_call`, `context_warning`, `subagent_complete`, …), matching the names the docs always used; it was the PascalCase variant name (`ApprovalRequest`, `ToolCall`, `SubAgentComplete`, …). Clients that match on `type` must switch. Session logs written by earlier versions still load (and `--resume`), since the old spelling is accepted when reading.
- The sub-agent system prompt no longer says sub-agents cannot ask questions when `ask` is available to them.

## [0.32.0]
### Added
- Inline notices in the TUI conversation: single muted rows with a glyph (never color-only) for what used to reach only the Logs panel. `✗ <code> — <message>` for errors (nothing cut; the context-cap error says to run `/compact`, start a new session or raise `[context] cap`), `⚠ Context nearly full: 87% (about 7.0k of 8.0k tokens, estimated)` when the context crosses 85% (and again at 95%), `⟳ Retry 2/3: <reason>` for provider retries (consecutive retries of one call update a single row), `■ Turn cancelled`, `⇄ Compacted 82k → 14k tokens (N messages summarized, estimated)`, and `✓`/`⚠`/`✗` rows for finished, stopped-early and failed sub-agents pointing to FleetView. Notices wrap like messages; the Logs panel keeps the verbose detail.
- `--resume` rebuilds the notices from the session log, in place among the repainted messages.
- New `context_warning` event (`level` warning/critical, `used_tokens`, `max_tokens`, `ts`; estimates), emitted once per level by top-level loops and re-armed after compaction. `model_call` events gain an optional `retry_limit` (set on provider-error retries).
### Changed
- A run or turn that ends in an error now emits an `error` event in every mode (TUI, headless, RPC) with a stable `code` (`model_error`, `context_cap_exceeded`, `max_iterations`, `stopped`, …), instead of only logging "Loop stopped". Sub-agent failures keep their `subagent_error` event, and interruptions their `interrupted` event.

## [0.31.0]
### Added
- Thinking blocks in the TUI conversation: a model's reasoning shows as a muted italic block above its answer, collapsed to `▶ thinking · N words` by default (click it or press `Enter` on the message to open it). While the model thinks the block is live (`▶ thinking… · N words`) and streams when open. Long blocks keep their newest 40 rows so the answer is never pushed out. `[ui] show_thinking = "collapsed" | "expanded" | "hidden"` picks the default (invalid values fail `okeanos config validate`); `hidden` renders nothing. Context handling, cost accounting and the headless/RPC events are unchanged.
- `--resume` now repaints the previous user and assistant messages in the conversation pane, with thinking blocks rebuilt from the session log.

## [0.30.0]
### Added
- File edits as diffs: `edit`, `write` and `delete` calls now show what they change. In the TUI the conversation row shows the path and `+N −M`; expanded (click or `Enter`), it shows numbered hunks with `+`/`-` prefixes (capped at 40 rows with a "… N more lines" row that expands on click or `Enter`). The approval modal shows the full diff in a scrollable region (`↑`/`↓`, `PgUp`/`PgDn`, `Home`/`End`, wheel) instead of the raw arguments. A patch that can't be applied shows `✗ preview failed: <reason>` instead of a blank diff. `delete` shows the removed text of a file, and path and size for directories and binary files.
- The preview is computed by the tool's own preflight (`Tool::preview`), so it equals the file after the call runs. `approval_request` events gain an optional `diff` (`path`, `change`, `added`, `removed`, `unified`, `note`, `error`) and allowed calls emit an ephemeral `diff` event (not session-logged); headless mode prints the diff with the approval request.
- `diff_add` / `diff_remove` theme tokens in `dark.toml` and `light.toml` (WCAG AA checked); theme files without them fall back to the dark values.
- New dependency: `similar` (pure Rust) for unified diffs.

## [0.29.0]
### Added
- TUI: slash commands typed in the prompt (`/undo`, `/redo`, `/provider`, …) now run instead of being sent to the model; unknown ones show an error. `Ctrl+P` opens the command palette and is shown in the key hints.
- TUI: `/model` opens a picker with the models of your configured providers and switches the running session to the one you choose (session only, history kept; only catalog models). `/provider` (alias `/config`) opens the provider setup.
- TUI: `↑`/`↓` in the prompt recall earlier prompts and commands from the session (and restore your draft); `PgUp`/`PgDn` now scroll the conversation even while the prompt is empty.
- TUI: when you scroll up and the newest message is out of view, a "↓ Jump to latest" button appears in the conversation; click it or press `Ctrl+End` to return to the end (`Ctrl+Home` goes to the oldest). `Home`/`End` during a turn were swapped and now go to the oldest/newest message.
- TUI status bar shows an MCP chip (`mcp: ✓ 2/2 (14 tools)`: how many enabled servers have tools available); the `status` event gains an optional `mcp` field.
### Changed
- TUI status bar is a single row: model, tokens, cost, retries (only when non-zero), MCP chip and permission mode. Elapsed time and the interactive mode are gone from it; the `status` event still carries them.
- TUI panes are flush with the screen edges and each other, with bold foreground titles; assistant text uses the normal foreground and keeps the accent color for highlights (role chip, inline code, links, heading markers). The right rail splits roughly 30% tool calls, 22% todos, 14% FleetView, rest logs.
- Log lines are always shown in full (wrapped); clicking one only selects it.
### Fixed
- Long messages in the conversation (assistant text, tool calls and results) and long Logs lines were cut off at the pane edge instead of wrapping. They now wrap on word boundaries with a hanging indent and re-wrap on resize.
- The input composer cut off the bottom of the conversation and right rail; panes now end above it. FleetView's frame was a different size from the other panes.
- Every reply was logged a second time in the Logs panel as "Task complete: <reply>".
- Typing `:` anywhere in the prompt opened the command palette instead of inserting a colon; `:` now only opens it on an empty prompt.

## [0.28.0]
### Added
- Provider setup: the model step now fetches the provider's model list from the base URL and API key you entered, with type-to-filter, arrow/wheel/click selection and `Ctrl+R` to reload; typing a model name by hand still works.
- TUI: `/config` command in the command palette reopens the provider setup.
- TUI input composer: click to place the cursor, drag to select, right click to copy the selection or paste the clipboard (system clipboard via `arboard`).
- Pasting multi-line text with the terminal's paste shortcut no longer submits the prompt at the first newline (bracketed paste on Unix; key-burst detection on Windows).
- TUI mouse support: wheel scrolls the conversation and right-rail panels; click selects items and expands details (tool calls, todos, sub-agents, log lines); click/wheel in the command palette, approval modal, welcome screen and provider step of the configuration modal.
- Configuration modal now offers Anthropic, OpenAI and Google Gemini and writes the matching `provider.kind`.
### Fixed
- Log panel timestamps counted up like a stopwatch (time since the entry); they now show the fixed time the line was logged.
- TUI showed a blank screen until the mouse moved (event loop read a second event after a non-key event, blocking on Windows).
- Arrow keys skipped rows on Windows (key-release events were handled as presses).
- A config saved by the provider setup failed validation ("model.capabilities must be explicitly set…") for almost every model, because only ~10 hardcoded model names were recognised. Validation now also accepts any model in the model catalog, and the setup writes explicit, cautious `[model.capabilities]` (small tier, text tool calls) for models the catalog doesn't know, and no longer pins `tier = "frontier"`.
- Configuring a provider in the TUI did nothing until restart: the loop kept the offline mock model, so prompts were answered with a canned "Task complete" that only showed in the logs. The saved provider now takes effect immediately, and submitting a prompt with no provider opens the setup instead of running the mock.
- Nothing the ReAct loop emitted reached the conversation, tool, todo or status panels in interactive mode (the loop was wired to a channel the UI never read), and the session log received no events.
- The UI froze while a turn ran, so approvals couldn't be answered and tokens didn't stream; the turn now runs concurrently with the UI and can be cancelled.
- The provider setup wrote `okeanos.toml` into the repository (risking a committed API key), overwrote an existing file, built the TOML by string interpolation (a quote in the key broke it) and skipped the model step for Ollama. It now merges into the user config (with a `.bak`), escapes values and always asks for the model.
- The user config directory was looked up through `$HOME`, which Windows doesn't set, so `~/.config/okeanos` was never found there.
- Welcome screen's action line was clipped by the panel height.
- Builds with `--no-default-features` (and `tui` or `config-file` alone) failed to compile. The library now builds with any feature combination; `tui` now pulls in `toml` (theme files) and the `okeanos` binary declares `required-features = ["config-file"]`.
- Input composer: editing non-ASCII text could panic (cursor mixed byte and char offsets), and a one-line composer had no row to draw its text in.
- Tool calls and FleetView agents were listed in random (hash) order and could reshuffle between frames; they now keep insertion/start order.
- Answering an approval prompt from the keyboard panicked after the modal cleared its request.

## [0.27.1]
### Changed
- Relicensed under AGPL-3.0-or-later (previously MIT).
- Release binaries now include the `rpc`, `mcp`, `otel` and `markdown` features, and are published as `.tar.gz` (Linux, macOS) or `.zip` (Windows) archives with a `SHA256SUMS.txt`.
- Documentation reorganized: new README, CONTRIBUTING and CHANGELOG, docs moved under `docs/design/`, roadmap and `AGENTS.md` rewritten.

## [0.27.0]
### Added
- Weak-model support, part 2 (M39): `[verify] on_fail/candidates`, per-model overrides under `[models."<id>"]`, `okeanos eval --suite weak-model`, behaviour-based tier adjustment.

## [0.26.0]
### Added
- Weak-model support (M38): the small tier gains `grep`/`glob`, forgiving edits, stall detection, goal pinning, optional `[verify]` config.
### Changed
- System prompts reworked per tier.

## [0.25.1]
### Changed
- Refactor only: `main.rs` split into `commands/`, `modes/` and `wiring`; `harness/react.rs` split into modules (M36).

## [0.25.0]
### Added
- OAuth for Streamable HTTP MCP servers; `okeanos mcp login` / `logout` (M35).

## [0.24.0]
### Added
- Multimodal MCP results; new `vision` model capability (M34).

## [0.23.0]
### Added
- Policy depth: exec-policy files, compound command parsing, `permissions.env_allowlist` (M33).
### Changed
- `run` / `job_kill` tool category changed from `network` to `process`.

## [0.22.0]
### Added
- Background processes (M32).

## [0.16.0] – [0.21.0]
### Added
- 0.16.0: skills, `[[hooks]]`, `okeanos --acp`, MCP overhaul (parallel connect, `tool_search`, `.mcp.json`, Streamable HTTP), `glob` tool, built-in MCP servers (M32a).
- 0.17.0: permissions, hooks and guardrails overhaul.
- 0.18.0: sub-agent spawning and planning overhaul.
- 0.19.0: model and surface portability, models.dev catalog.
- 0.20.0: observability, tracing and evals.
- 0.21.0: IO safety and reliability hardening.

## [0.15.0]
### Added
- Incremental `tool_output` event. Consumers matching `Event` exhaustively must handle it (M31).

## [0.14.0]
### Added
- Optional OS sandbox via `permissions.sandbox` (default `none`) (M30).

## [0.13.0]
### Added
- `permissions.extra_write_roots`.
### Changed
- Execution hardening (M29): `run` defaults to a 120 s timeout, scrubs secret env vars and closes stdin; `write`/`edit`/`delete` refuse paths outside the project root, `.git` and `.env*`; `allow-always` on `run` is command-scoped.

## [0.12.0]
### Added
- Durable cross-session memory: `[memory]` config and the `remember` tool; project instructions in the system prompt (M28).

## [0.11.0]
### Added
- Multi-agent delegation: `agent` tool, agent profiles, approval bubbling (M27).

## [0.9.0]
### Added
- Markdown rendering in the TUI behind the `markdown` feature (M26).

## [0.8.0]
### Added
- Confirmation for expensive calls (M24).

## [0.7.0]
### Added
- TTL cache for read-only tool results (M23).

## [0.6.0]
### Added
- Session log rotation / compression (M22).

## [0.5.0]
### Added
- MCP client (M21).

## [0.4.0]
### Added
- WebSocket RPC transport (M20).

## [0.3.0]
### Added
- Anthropic, OpenAI and Google providers (M19).

## [0.2.0]
### Added
- Context compaction (M18).

## [0.1.0]
### Added
- MVP (M0–M17): ReAct loop, tool system, approval policy, JSONL sessions with resume, git snapshots with `/undo` and `/redo`, cost budget, TUI, headless/RPC mode.
