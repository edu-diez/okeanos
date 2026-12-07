# TUI Design

Visual design and art direction for the okeanos TUI. This is the visual spec: don't deviate from colors, layout regions, tokens or the §7 event map without design review.

Related: [product-spec.md](product-spec.md), [../architecture.md](../architecture.md)

## Summary

okeanos is a single static Rust binary that turns an LLM into an autonomous coding agent (ReAct loop, tool calls, approval policies, todo tool, headless/RPC mode, JSONL session log, git snapshots). The primary interface is a terminal TUI; headless/RPC mode emits the same state as JSON. This document defines the visual design so the TUI can be built and extended without visual rework.

## 1. Art direction principles

Five axioms:

1. **Information density over chrome.** Every character cell carries status or content. Decorative borders are used only where they structurally separate regions; no filler patterns, no gradients for decoration alone.
2. **Status is always visible.** Model, token count, cost, elapsed time, and retry state never hide behind modals or scroll. They live in a persistent status bar.
3. **Approval interrupts deliberately.** Tool approval demands full attention: centered modal, high contrast, explicit allow/deny/allow-always choices, keyboard-first. No subtle cues.
4. **One source of truth.** The TUI and headless/RPC JSON are views of the same state machine. Every visual change maps 1:1 to a JSON event; headless is not a second-class UI.
5. **Respect the terminal.** Professional at 80×24, comfortable at 120×40, graceful under resize. Works on default terminal colors with optional theme override.

## 2. Color palette

### Dark mode (primary)

Canvas: `#0b0e11` (near-black, cool) · foreground: `#e2e8f0` · muted: `#94a3b8` · border: `#1e293b`

| Role | Hex | Use | Contrast vs `#0b0e11` |
|------|-----|-----|----------------------|
| ok | `#4ade80` | successful tool result, completed todo | ~11.5:1 (AAA) |
| warn | `#fbbf24` | retrying, rate-limit warning, stale snapshot | ~11.6:1 (AAA) |
| error | `#f87171` | failed tool call, auth error, parse error | ~7.1:1 (AAA) |
| pending | `#94a3b8` | in-progress stream, queued call | ~7.7:1 (AAA) |
| tool | `#818cf8` | tool-call name, args chip | ~6.6:1 (AAA) |
| system | `#cbd5e1` | log lines, file paths, meta text | ~13.2:1 (AAA) |
| user | `#e2e8f0` | user message bubble | ~16:1 (AAA) |
| assistant | `#818cf8` | assistant message bubble | ~6.6:1 (AAA) |
| diff_add | `#86efac` | added diff lines (always with `+`) | ~13.8:1 (AAA) |
| diff_remove | `#fca5a5` | removed diff lines (always with `-`) | ~10.2:1 (AAA) |

### Light mode variant

Canvas: `#f8fafc` · foreground: `#0f172a` · muted: `#475569` · border: `#cbd5e1`

| Role | Hex | Contrast vs `#f8fafc` |
|------|-----|----------------------|
| ok | `#15803d` | ~4.7:1 (AA) |
| warn | `#b45309` | ~4.6:1 (AA) |
| error | `#b91c1c` | ~6.3:1 (AAA) |
| pending | `#475569` | ~6.8:1 (AAA) |
| tool | `#4338ca` | ~7.3:1 (AAA) |
| system | `#475569` | ~6.8:1 (AAA) |
| user | `#0f172a` | ~17.8:1 (AAA) |
| assistant | `#4338ca` | ~7.3:1 (AAA) |
| diff_add | `#166534` | ~6.8:1 (AA) |
| diff_remove | `#991b1b` | ~7.9:1 (AAA) |

### Contrast rationale

- Small body text meets WCAG AA (4.5:1) minimum on both canvases; headings and badges target AAA (7:1).
- Status is never color-only: ok/warn/error/pending are paired with distinct glyphs (✓/⚠/✗/⟳) and text labels, so colorblind users and monochrome terminals are not disadvantaged. Diff lines are paired with `+`/`-` prefixes and line numbers.
- Semantic hues shift lightness between modes (lighter accents on dark canvas, darker accents on light canvas) rather than inverting hue, keeping meaning constant.

## 3. Typography

Single monospace stack with graceful fallback:

`"JetBrains Mono", "Fira Code", "Cascadia Code", "Hack", "IBM Plex Mono", monospace`

Requirements: box-drawing (`─ │ ┌ ┐ └ ┘`), block elements, and braille spinner glyphs must render. Nerd Font icons are optional with a text fallback. Ligatures off by default.

| Level | Size | Weight | Color (dark) | Use |
|-------|------|--------|--------------|-----|
| Heading | 1× body | regular | `#e2e8f0` | pane titles, Markdown headings |
| Label | 1× body | regular | semantic role | role labels, tool names, status labels |
| Body | 1× | regular | `#e2e8f0` | message text, args, results |
| Mono-data | 0.9× | regular | `#cbd5e1` | JSON, file paths, diff hunks |
| Muted | 0.9× | regular | `#94a3b8` | timestamps, retry counts, log tail |

Terminal note: one character cell equals one grid unit; most terminals render cells at roughly 2:1 width-to-height, so vertical motion feels slower than horizontal. Design for cell grids, not pixels.

Conversation and sidebar text use regular weight; bold is reserved for explicit Markdown emphasis of words or phrases. Role labels use bracketed, standalone headers (`[user]`, `[assistant]`, `[tool]`, `[system]`) in their semantic foreground color, not filled rectangles. Message bodies start on the next row with a consistent two-cell indent; wrapped paragraphs, headings and lists share that left edge. Tool names retain their semantic foreground color. Markdown headings use `#` markers with blank space around the block, not solid blocks. Approval and modal action focus remain high contrast.

**Markdown content.** The default build formats both streaming and completed assistant answers. `plain` mode remains a literal-text opt-out. Inline code uses the tool accent on the code-block background without backtick delimiters; bold/italic prose keeps its Markdown meaning. Every unordered item has a bullet; ordered lists retain their starting number, increment every item and use hanging indents (including nested lists). Paragraphs and block boundaries remain separated. Tables have wrapped, padded columns with separators and a header rule; when the columns cannot fit legibly, each row becomes a group of labelled cells instead of concatenated text. Links show their label followed by their individual destination in parentheses (autolinks show the URL once). The TUI does not emit row-wide hyperlinks or apply link underlines to surrounding prose; terminal URL detection/opening is terminal-dependent. Pointer feedback remains background-only on the current row.

## 4. Layout grid

Grid unit: 1 terminal character cell. The right rail is a separate column when space allows; it never folds beneath or overlays the conversation.

### Breakpoints

| Size | Mode | Layout |
|------|------|--------|
| 80×24 | minimum | Single column: header (1 row), conversation (remaining space), **input composer (always visible)**, status bar (1 row). Sidebar hidden. Welcome screen overlays as a centered modal; composer remains visible and focused beneath it. |
| 120×40 | comfortable | Conversation left, right rail (one quarter of the width, clamped to 25–36 columns: todos + FleetView + log tail), **input composer (1–10 rows)**, status bar bottom (1 row). |
| < 100 cols | narrow | Sidebar hidden; the conversation keeps the full available width and height above the composer. |
| < 40 rows | short | At 100+ columns and more than 24 rows, retain the narrow right rail beside the conversation. At 24 rows or fewer, hide it. Composer height is capped to leave at least 3 conversation rows. |

**Input composer visibility**: The input composer is **always rendered** in the main layout (above status bar). The welcome screen renders as a centered modal overlay that does **not** replace the main layout. On first run with no config, the composer starts focused with placeholder "Describe what you want to do…" and key hints visible. The welcome modal offers a "Configure provider" action (Enter) alongside "Dismiss" (Esc).

**Pane frames.** Every pane draws its border exactly on its region, so frames are flush with the screen edges and with each other (no inset, no gaps). Content is padded one cell horizontally inside the frame. The composer's height is subtracted from the conversation and right rail, so no pane is cut off by it. Pane titles use the foreground color in regular weight, not the dim border color. The right rail splits ~30% todos, ~20% FleetView and the rest logs (evenly when short). There is no separate tool-call panel: every call, its arguments and its result are in the conversation (item 1), and a running tool's live output shows under its row when visible.

**Text color.** Assistant message text uses the canvas foreground; the accent colors (ssistant, 	ool) are for highlights only: the role chip, tool names, inline code, links, heading markers.

### Region definitions

- **Header** (1 row): app name, mode indicator (interactive / headless / RPC), connection dot.
- **Conversation pane** (main): scrollback of user/assistant/tool messages; assistant streams with typewriter cursor.
- **Right rail** (wide, above minimum height): todo panel, FleetView, log tail panel (stacked).
- **Status bar** (1 row, bottom): model (followed by the reasoning level in parentheses, e.g. `claude-sonnet-5.5 (high)`, only when a level other than `default` is set, M53), input tokens with cached-input subset, output tokens, estimated cost, retry count (only when non-zero), MCP chip, permission mode. Always visible. Cached input reads render as `tokens: 120 (40 cached)/8`; the count is cumulative across model calls. Estimated cost is labelled `cost est`. Elapsed time and the interactive/headless mode are not shown (both stay in the `status` event). The MCP chip (`mcp: ✓ 2/2 (14 tools)`; compact `mcp: ✓2/2`) shows servers with tools available (connected or cached) over enabled servers, and appears only when at least one MCP server is configured. Glyph/role: `✓` ok (all), `⚠` warn (some), `✗` error (none).
- **Input composer** (1+ rows, above status bar): multi-line text area for user prompts; **always rendered in layout**; stays editable during an in-flight turn (prompts are queued, §5.9). Key hints, placeholder and slash commands: see §5.9.
- **Modal layer** (overlay): approval/confirm, question card, command palette, welcome screen, configuration modal. Centered, dims background.
- **Welcome overlay** (centered modal): shown on first run when no config; offers "Configure provider" and "Dismiss" actions; dims background; input composer stays visible and focused beneath.
- **Command palette** (overlay): center-bottom, searchable command list (`/undo`, `/redo`, `/help`, …).

Responsive behavior: on resize, regions reflow immediately; modal overlays re-center; conversation scroll position is preserved. Hidden panels keep receiving events but have no mouse hit regions.

**Read-only activity and pointer feedback.** Consecutive runs of two or more local `read`/`grep`/`glob` calls within an assistant message collapse into one `▶ ✓ Explored · 3 read, 2 grep` row. The row reports running and failed counts; failures are never presented as success. Click the group or press Enter on its message to reveal individual call rows, then expand each for arguments/results as described below. Thinking opens first on Enter; subsequent presses reveal groups, expand calls, show full diffs and finally collapse everything. Writes, processes, unknown/MCP tools and isolated calls remain separate. Grouping changes only presentation, never events or session logs. The selected message has only a gutter marker, with no whole-message background or bold styling. The pointer highlights only its current conversation row, preserving the row's foreground colors and weight; moving outside removes that highlight.

## 5. Component hierarchy & wireframes (descriptions only)

No code here — structural descriptions for implementation.

**M46 `/context` command:** Writes the next-request estimate to the log tail, including total context-cap share, system prompt, conversation history, total/per-tool schemas, and per-file instruction counts (including omitted bytes), memory index and skills index. Prompt subsections are included in the system-prompt count and are not additive. All counts say they are estimates; RPC and WebSocket RPC return the same structured fields from `context`.

1. **Conversation pane** — vertical message list. Role headers, body indentation and Markdown formatting follow §3; assistant messages use streaming token render. **Tool calls** are one row each, indented under the assistant turn and collapsed by default: `▶ ✓ grep "TODO" in src · 37ms` — expand glyph, status (`✓`, `✗`, or an animated braille spinner while the call runs, `⟳` with reduced motion), the tool-name chip, what the call acts on (the path for `read`/`write`/`edit`/`delete`, `"pattern" in path` for `grep`, the pattern for `glob`, the command line for `run`, else the most telling argument, never the call id), and when the call has finished its duration (`37ms`, `1.2s`, `2m 05s`, plus `· truncated` when the output was cut). A failed call also shows the first line of its error in the error color: `✗ run cargo test — error: no such command · 2.5s`. The result joins the call's row instead of adding one. Expanded (click the row, or `Enter` on the selected message) it lists the arguments as JSON (20 rows) and then `output:` with the result (30 rows); a call with a diff shows the diff instead of the arguments (below). While a call runs, the newest 8 lines of its live output show muted under the row, until its result arrives; a turn that is cancelled or fails stops the spinner of calls still waiting and marks them `✗`. **Scrolling** is by row: the wheel moves 3 rows a notch (the first and last message may be cut by the edge), `PgUp`/`PgDn` move a page less one row, `Ctrl+Home` jumps to the oldest message and `Ctrl+End` to the newest. While the content is taller than the pane a scrollbar sits on the right border (a `█` thumb on a `│` track, no arrows); click the track to jump there or drag the thumb. `↑`/`↓` select the previous or next message (and bring it into view); scrolling away from the selected message selects one that is in view, so `Enter` always acts on something visible. Newest message at bottom; autoscroll follows the stream until the user scrolls up, and resumes when the view reaches the end again. While the newest output is out of view (scrolled up), a "↓ Jump to latest · Ctrl+End" button floats over the bottom-right corner of the pane; clicking it or pressing Ctrl+End selects the newest message and resumes autoscroll. **File edits as diffs (M40):** an `edit`, `write` or `delete` call shows its path after the name chip — `▶ ✓ edit src/lib.rs +3 −1 · 16ms`, with `new`/`deleted` for creates and removals, or `✗ preview failed` when the preflight fails. Expanded (click the row, or `Enter` on the selected message), it shows the hunks instead of the JSON arguments: a muted `@@` header per hunk, then rows `<line number> <+|-|space> <text>` (the number is the new-file line, the old-file line for removals). Added rows use `diff_add` with a `+`, removed rows `diff_remove` with a `-`; the prefix means color is never the only cue. Long rows wrap with a hanging indent under the text, tabs become spaces and control characters are drawn as `·`. At most 40 rows show; the rest collapse into a `… N more lines · click or Enter to show all` row (a click on it, or a further `Enter`, shows everything; `Enter` once more collapses). A preflight error replaces the hunks with `✗ preview failed: <reason>`; calls with nothing to show (identical content, binary files, directories) show the note instead. The diff is inline at every width: side-by-side at 120+ columns was rejected because the conversation pane is only ~60% of the width there and code lines would wrap more, not less. **Thinking blocks (M41):** when an assistant message carries thinking, a muted italic block starts its body above the answer, below the role header. Its own header reads `▶ thinking · 42 words`. `[ui] show_thinking` picks `collapsed` (default: one row; click it or press `Enter` on the selected message to open it), `expanded` (open by default, still collapsible) or `hidden` (nothing is rendered). While the model is thinking the block is live: `▶ thinking… · N words`, and when open its text streams; the first answer token ends the live state. An open block shows rows `│ <text>` that wrap with a hanging indent and, past 40 rows, keep the newest with a `… N earlier lines` row, so the answer is never pushed out of the message cap. `Enter` on a message with thinking opens the block first, then continues with its tool calls (expand, show all diff rows) and finally collapses everything. Control characters are drawn as `·`. The block is UI only: it is not part of the visible answer and changes neither context handling nor cost. A retried model call drops its partial block; an interrupted turn keeps it, no longer live. Providers that only report a reasoning summary (OpenAI Responses, Gemini) show that summary as the block; a model that reports nothing readable (including redacted Anthropic thinking) shows no block. A resumed session (`--resume`) repaints user and assistant messages in the pane from the session log, with each block rebuilt from `Message.thinking`. **Inline notices (M43):** events that used to reach only the Logs panel show as one muted row between messages, led by a glyph so color is never the only cue: `✗ <code> — <message>` for an error (in the error color, wrapped, never truncated; the context-cap error names the next step), `⚠ Context nearly full: 87% (about 7.0k of 8.0k tokens, estimated) · /compact frees space` when the context first reaches 85% (`Context almost out` at 95%), `⟳ Retry 2/3: <reason>` for a provider retry (a context-overflow retry reads `Retrying: <reason>`; the reason is cut at 160 characters with `…`, the Logs panel keeps the rest), `■ Turn cancelled`, `⇄ Compacted 82k → 14k tokens (12 messages summarized, estimated)` (`Pruned old tool output …` when only tool output was cleared) and, for sub-agents, `✓ <summary> · see FleetView`, `⚠` for one that stopped early and `✗ Sub-agent '<id>' failed (<code>): <message> · see FleetView`. Rows wrap with a hanging indent under the glyph; control characters are drawn as `·` and line breaks become spaces. Consecutive retries of one model call update a single row instead of stacking, and a cancellation reported twice shows once. A notice is not a message: streaming text, tool calls and results keep attaching to the last message even when a notice arrives after it. A resumed session rebuilds the notices from the logged events, in place among the repainted messages. **Questions (M42):** a question the model asked collapses, once resolved, to one muted row led by `?` — `? asked: <question> → <answer>`, with `(cancelled)` when it was dismissed and `(no user available)` when nobody could answer; question and answer are cut at 200 characters with `…`. Nothing is added while the question is open (the card in item 13 is the live view), and a resumed session rebuilds the row from the logged `question`/`answer` events; a question that never got an answer shows nothing.
2. **Streaming token render** — monospace text with a blinking block cursor at the insert point; typing indicator (three pulsing dots) while the model is thinking between tokens.
3. **Tool-call rows** — see item 1: name chip (`tool` color), a summary of the arguments, status (`pending` spinner → `✓`/`✗`) and duration on one row; arguments and result expand in place. There is no separate panel.
4. **Approval/confirm modal** — centered, full width at narrow sizes. Title "Approve tool call?", tool name + args preview, three actions: Allow / Deny / Allow always for this session. Keyboard-first: Enter allows, Esc denies, arrow keys move focus. High-contrast focus ring. For `edit`/`write`/`delete` the request carries a diff (M40): the tool line also shows the path and `+N −M`, and a scrollable region (modal ~75% of the height, 12–32 rows, up to 110 columns) replaces the argument preview, rendered like the conversation diff but uncapped. `↑`/`↓`, `PgUp`/`PgDn`, `Home`/`End` or the wheel scroll it (a hint row shows the visible rows); `←`/`→`/`Tab` still move the button focus and scrolling never decides. A preflight failure shows `✗ preview failed: <reason>` in that region.
5. **Todo panel** — ordered list; each row shows checkbox glyph (`[ ]` / `[x]`), short title, status chip. Add via `/todo`; completing toggles the row. Completed items fade to `muted`.
6. **Status bar** — left-to-right: model name (with the reasoning level in parentheses when one is set), `tokens in (cached)/out`, estimated cost, elapsed time, retry count (only when non-zero), MCP chip, permission mode. One row at every size.
7. **Command palette** — centered overlay listing `/undo`, `/redo`, `/help`, `/approve`, `/deny`, `/todos`, `/logs`, `/context`. Prefix/fuzzy match as you type; Esc closes; Enter runs. Opens with `Ctrl+P` at any time, or `:` when the composer is empty (so colons can still be typed in prompts).
8. **Log tail panel** — newest JSONL line at bottom; autoscroll on new lines; each line is stamped with the fixed local time it was logged (`HH:MM:SS`, never a running counter); level color (`system`/`ok`/`error`); optional filter chips.
9. **Input composer** — multi-line text area. Long lines **wrap** at the edge of the box (after a space where possible, inside a word that does not fit), so the text is never cut off or runs out of the frame; one cell stays free at the end of each row for the cursor. The box grows with the wrapped rows up to 10, then scrolls to keep the cursor row visible. `↑`/`↓`/`Home`/`End` and clicks work on the wrapped rows, as on the lines they come from. **Always rendered in layout**, not hidden by welcome screen. Placeholder: "Describe what you want to do…" (no config) or "Type your prompt…" (config loaded). Key hints on right: `Enter` send · `Shift+Enter` newline · `Ctrl+C` cancel · `Ctrl+D` exit. During an in-flight turn the composer stays editable (cursor, selection, paste, history and mouse work as at idle; the box border turns `warn`) and its hint row shows that the agent is working, however long the turn runs: `⠹ Working… 1m 23s · Esc to cancel` (braille spinner at ~100 ms a frame, a static `…` with reduced motion, and the time since the turn began), with ` · N queued` before `Esc` when prompts wait. **Steering (M45):** `Enter` during a turn *steers* it: the message goes to the running agent, which reads it at its next step (after the model call or tool calls in progress finish; the turn is not interrupted) and answers it. Until then it shows after all output as a muted row, a muted `user` chip then `steering · <text>`, and the hint row says ` · N steering` (at most 5; a full inbox keeps the text and says so). When the agent takes it, the row becomes a normal `user` message marked `steered · <text>` at that point of the conversation, and `--resume` repaints it the same way. With a draft in the box and room on the row, the hint also names the keys: `⠹ Working… 12s · Enter steers · Alt+Enter queues · Esc to cancel`. A message the turn did not pick up (it ended or was cancelled first, or the inbox refused it) moves to the front of the queue instead of being lost. **Queue (M44):** `Alt+Enter` during a turn queues the prompt for after it (at most 5; a full queue keeps the text and says so in the hint row) and the conversation shows it after all output as a muted row, a muted `user` chip then `queued · <text>`, wrapped like a message. Output that arrives meanwhile stays above queued rows, and they leave the pane when sent (the prompt then appears as a normal `user` message). When the turn ends normally the oldest queued prompt is sent as a normal turn, one at a time. A cancelled or failed turn *holds* the queue (the rows stay, the hint reads `N queued · Enter: send next · ↑: edit · Esc: clear · Ctrl+P: commands`): `Enter` on an empty composer releases it, `↑` on an empty composer takes the newest queued prompt back into the composer (also during a turn) and `Esc` at idle clears it. `Esc`/`Ctrl+C` during a turn cancel the turn only. Slash commands run or are refused at once, never queued: `/model`, `/thinking`, `/undo`, `/redo` and `/compact` during a turn say `<command> is available when the turn ends.` (hint row and log). A question card or the approval modal still takes every key, so nothing reaches the composer or the queue while one is open. Headless/RPC have no composer, so the queue has no event; steering has one (`message` with `steered`, §7) and an RPC `steer` method. Supports slash commands inline (`/undo`, `/redo`, `/help`, `/todos`, `/logs`, `/approve`, `/deny`, `/compact`, `/rotate`, `/provider`, `/model`, `/thinking`; `/config` is an alias of `/provider`): `↑`/`↓` recall earlier prompts and commands from this session (`↑` on the first row, `↓` on the last; `↓` past the newest restores what was being typed; inside a multi-line or wrapped prompt they move the cursor first). a prompt that is a single `/word` runs the command instead of going to the model; an unknown one shows an error and stays in the composer. Text with spaces or further slashes (`/etc/hosts`, `/undo the change`) is an ordinary prompt. Key hints: `Enter` send · `Shift+Enter` newline · `Ctrl+P` commands · `Ctrl+D` exit.

10. **Welcome screen** — centered modal overlay (not a full-screen replacement) shown on startup when no config exists and no prompt provided via CLI. Panel contains: app name/version, provider/model status (configured / not configured), key bindings summary (`Ctrl+P` palette, `Enter` send, `Shift+Enter` newline, `Ctrl+C` cancel, `Ctrl+D` quit), and two actions: **[Enter] Configure provider** · **[Esc] Dismiss**. Does not auto-dismiss on arbitrary keys. Dismisses on Esc or when "Configure provider" completes. Input composer remains visible and focused underneath.
11. **Configuration modal** — centered overlay (~70% width, max 100 cols). Stepper flow: **Step 1: Provider kind** (radio/list: OpenRouter, Custom OpenAI-compatible, Ollama, Anthropic, OpenAI, Google Gemini; default OpenRouter) → **Step 2: Base URL** (prefilled per provider, editable) → **Step 3: API key** (password masking toggle; hint: use `{env:VAR}` or `{file:path}`; validation: non-empty unless Ollama) → **Step 4: Model** (required for every provider, including Ollama; on entering the step the provider's model list is fetched from the base URL entered in step 2 — `GET {base}/models` for OpenAI-compatible endpoints, `{base}/v1/models` for OpenAI and Anthropic, `{base}/v1beta/models` for Gemini, with the API key resolved from `{env:VAR}`/`{file:path}` if used. The model field doubles as the filter: every typed word must appear in the display name or id, case-insensitively; `↑`/`↓` (or the wheel) move through the matches, `Enter` or a click takes the highlighted one, and `Ctrl+R` reloads the list. With nothing highlighted `Enter` uses exactly what was typed, so a model missing from the list — or a provider with no listing endpoint, a bad key or a slow server, which shows a one-line reason instead of the list — can still be entered by hand) → **Step 5: Confirm & write** (summary panel; Enter merges the settings into the **user config** `<user config dir>/config.toml`, i.e. `~/.config/okeanos/config.toml` or `%USERPROFILE%\.config\okeanos\config.toml` (or under `$XDG_CONFIG_HOME`), so it applies to every project and a pasted key can't end up in a repo. An existing file keeps all its other settings, is copied to `config.toml.bak` first and is never overwritten if it isn't valid TOML (the error is shown in the modal and nothing is written); a new file is created with `0600` permissions on Unix. If the catalog or the selected provider listing supplies both context size and tool support, the confirm step names that source and does not pin fallback capabilities. Otherwise it saves cautious `[model.capabilities]` values for anything still missing (including a small tier and no native tools when tool support is unknown); the confirm step identifies the fallback. Ollama needs no key, so `api_key = "ollama"` is written to mark the provider configured. On success the modal closes, the welcome screen is dismissed, the running session switches to the new provider immediately (conversation history is kept), and the composer placeholder changes to "Type your prompt…"). Submitting a prompt while no provider is configured does not run it: the prompt is put back in the composer, a warning is logged and this modal opens; it can also be reopened with `/provider` typed in the composer, or from the palette. It sets up providers only; `/model` switches models (item 12). Navigation: `Tab`/`Shift+Tab` between fields, `Enter` next step, `Esc` back/cancel, `Ctrl+C` abort entirely. High-contrast focus ring; reduced-motion respected.
12. **Model picker** — centered overlay (~70% width, max 100 cols) opened by `/model` (palette or composer) at idle; refused with a log warning during a turn or when no provider has an API key (pointing to `/provider`). Lists the models of every configured provider (the default `[provider]` and each `[providers.<name>]` that has an API key), fetched in parallel with the same listing requests as the configuration modal's Model step; each successful listing refreshes its per-provider metadata cache, and a provider that fails shows a one-line reason while the others stay usable. Non-chat entries are omitted. Rows read `<provider> · <model>`, the running model is marked `(current)`. Type to filter (every word must appear, case-insensitive), `↑`/`↓`/`PgUp`/`PgDn`/wheel move, `Enter` or a click switches, `Esc`/`Ctrl+C` or a click outside cancels. The switch applies to the running session only (nothing is written to the config) and keeps the conversation history: models of `[providers.<name>]` become `<name>/<model>`; ids of the default provider whose prefix names a `[providers.*]` entry are omitted because they could not be routed back to it. A model is switchable only when context size and tool support are stated by the catalog, provider listing or explicit config (tier defaults do not satisfy these requirements); otherwise the picker refuses it with a log error naming the missing field and the `[models."<id>"]` key that can declare it (product-spec FR-84). Pinned `model.tier`/`max_context`/`max_output`/`temperature`/`[model.capabilities]` (which describe the configured model) are not applied to the picked one. The result is reported as a log event (`Now using …`) and the next `status` event carries the new `model`.
12a. **Reasoning picker (M53)** — small centered overlay (~40% width, 30–60 cols, at most 10 rows plus the title) opened by `/thinking` (palette or composer) at idle; refused during a turn with `/thinking is available when the turn ends.` like `/model`. Title ` Thinking · <model> `. Rows: `default (model decides)` first, then the levels the running model accepts, in the order they are declared, each as plain text (`low`, `medium`, `high`, `xhigh`, `max`, or whatever the model lists); the active one is marked `(current)` and the selected row is drawn with the reversed accent bar plus a `▸` marker, so color is never the only cue. The last row is a muted hint: `↑/↓ choose · Enter set · Esc cancel`. `↑`/`↓`/`Home`/`End`/wheel move, `Enter` or a click sets, `Esc`/`Ctrl+C` or a click outside cancels; there is no filter because the list is short. The choice applies from the next model call of the session only and is not written to the config. `default` sends no reasoning parameter, so the model or provider decides; it is not a level and never appears as one in the status bar. A level is only offered when the model's list is known (user `reasoning_levels` or the bundled table, see product-spec FR-83); with no list the command logs `No reasoning levels are known for <model>. List them under [models."<model>"] reasoning_levels in your config.` and opens nothing. Switching models with `/model` keeps the level when the new model lists it and otherwise returns to `default` with a log notice. The result is a log event (`Thinking set to high.` / `Thinking set to default.`) and the next `status` event carries the level.
13. **Question card (M42)** — centered overlay (80% of the width, 50–90 cols) for the `ask` tool, drawn above the approval modal and below the command palette; the card takes every key, so the composer is untouched while it is open. Title ` Question ` (` Question · N more waiting ` when concurrent sub-agents queued more; the oldest shows first), the question wrapped (at most 6 rows, then an explicit `…`), then the rows: `▸ 1. SQLite` for the selected option (reversed accent bar plus the marker, so color is never the only cue) and `  2. Postgres` for the others, each option's description muted underneath, and `  N. Other…` last when free text is allowed alongside options. When the card would not fit (80×24 with eight described options) only the selected option's description is shown. The last row is a muted hint: `↑/↓ or 1-N choose · Enter confirm · Esc cancel`. `↑`/`↓`/`Tab`/`Shift+Tab`, `Home`/`End` or a number key `1`–`9` select (a number only selects), `Enter` confirms; on `Other…` it opens the text field instead. The text field (also the whole card for a question without options) is one row with a reversed cursor cell that scrolls horizontally; `←`/`→`/`Home`/`End`/`Backspace`/`Delete` edit, a paste is flattened to one line, `Enter` sends (blank text is not an answer), `Esc` returns to the options — or cancels when there are none — and the hint reads `Enter send · Esc back · Ctrl+C cancel` (`Enter send · Esc cancel` without options). `Esc` and `Ctrl+C` dismiss the question and give the model a cancelled result; the card captures every key (only `Ctrl+P` still opens the palette), so they do not cancel the turn, and a further `Esc` once the card has closed does. Mouse: a click on a row selects it, a click on the selected row confirms it, the wheel moves the selection and clicks elsewhere are swallowed. Labels and descriptions are cut with `…` and control characters are drawn as `·`. The card closes when its answer arrives (from any source), when the turn ends or fails, or when the sub-agent that asked finishes. A resolved question collapses into the conversation (item 1).

**Provider editing and model labels.** The configuration modal's URL, API-key and model fields show a steady reversed cursor cell; long fields scroll horizontally to keep it visible. `←`/`→`/`Home`/`End`/`Backspace`/`Delete` edit at the cursor. `Ctrl+V` (also `Shift+Insert`), a right click inside the modal, or terminal paste inserts the complete clipboard text into the current field without advancing the step; surrounding whitespace and control characters are dropped, and keys remain masked. Control shortcuts never insert literal letters. Setup model rows, its confirmation summary, `/model` rows and the status bar use the provider's display name when supplied, otherwise the unchanged ID. If multiple entries in one provider's full listing have the same display name, setup and `/model` list rows append the wire ID in parentheses: `<display name> (<id>)`. This suffix remains when filtering leaves only one alias; unique names and names shared only across different providers stay unchanged. `/model` filtering also matches both names and IDs, plus the provider label. Display names never replace routing IDs, saved model IDs or `status.model`. The status bar picks up refreshed cached names without waiting for another turn.

**Mouse.** Mouse is always captured; every mouse action has a keyboard equivalent. Overlays capture the mouse first (config modal → model picker → welcome → question card → approval → palette), mirroring key routing. Left click activates, wheel scrolls:
- **Conversation** — wheel scrolls 3 rows per notch (rows, not messages; a message taller than the pane scrolls inside it) and reaching the end resumes autoscroll. Click selects a message; clicking a tool call/result header expands or collapses it. The scrollbar on the right border can be clicked (the view jumps to that point) or dragged; the drag keeps the mouse until the button is released.
- **Right rail** (todos, FleetView, logs) — wheel over a panel scrolls its list (3 lines per notch in single-line lists). Click selects an item and shows its detail: todos and FleetView agents show their full message wrapped beneath the row. Log lines are always shown in full, wrapped under the message text; clicking one only selects it. Clicking the collapsed todo summary expands the panel. Item order is stable (insertion/start order).
- **Wheel elsewhere** (header, composer, status bar) scrolls the conversation.
- **Command palette** — click a command to run it; click outside closes; wheel moves the selection.
- **Approval modal** — click Allow / Deny / Allow always. Clicks elsewhere are ignored (no accidental approval, no click-through).
- **Question card** — click an option to select it, click the selected one to confirm; wheel moves the selection. Clicks elsewhere are swallowed; the text field has no mouse handling.
- **Welcome screen** — click "Configure provider" or "Dismiss".
- **Input composer** — left click places the cursor on the clicked character; left drag selects (the drag may leave the composer and spans lines); typing, Backspace or Delete replaces/removes the selection, and any cursor key clears it. Right click copies the selection to the system clipboard and deselects, or, with no selection, pastes the clipboard at the cursor. Pasted text has line endings normalized, tabs turned into two spaces and other control characters dropped. Pasting with the terminal's own shortcut never submits the prompt: on Unix terminals bracketed paste (`Event::Paste`, enabled at startup and restored on exit) delivers the text as one event, and on Windows consoles (which can't bracket pastes) an Enter arriving within 20 ms of another key is treated as a pasted newline. The configuration modal's text fields accept pastes too (surrounding whitespace dropped). If the system clipboard is unavailable (e.g. headless Linux), copy/paste still works within okeanos and a warning is logged. The selection is drawn with the `canvas-border` background and the cursor as a reversed cell over the current character, so the text never shifts.
- **Configuration modal** — on step 1, click a provider to select it and continue; wheel moves the selection.

## 6. Motion & transitions

| Moment | Default animation | Reduced-motion alternative |
|--------|-------------------|----------------------------|
| Typing indicator | Three dots pulse, 600 ms cycle | Static `…` |
| Spinner (bounded retries) | Braille frame cycle, ~100 ms per frame | Static `…` or last frame |
| Unbounded wait | Continuous spin | Static glyph |
| Turn in progress (composer hint, running tool-call rows) | Braille spinner, ~100 ms per frame, with elapsed time | Static `…` / `⟳` |
| Modal open/close | Slide-in + fade, ~180 ms ease-out | Instant appear/disappear |
| Git snapshot progress | Filled bar + percent + elapsed, linear | Static percent text |
| Token stream | Typewriter appearance, cursor blink | Instant line appearance, no blink |
| Status changes | Cross-fade badge color, ~150 ms | Instant color swap |

All motion is optional and disabled together (one reduced-motion setting, also honored by headless JSON parity — see §7). Cursor blink can be disabled independently for accessibility.

## 7. Headless/RPC visual parity

The TUI consumes the same event stream that headless/RPC mode emits to stdout. Every visible state has a 1:1 JSON event:

**Naming.** The event names in the table are the value of the JSON `type` field, which carries the other fields alongside it: `{"type":"approval_request","id":…}`. They are snake_case throughout, including `subagent_progress`, `subagent_complete` and `subagent_error`. Before 0.33.0 `type` was the PascalCase variant name (`"ApprovalRequest"`, `"SubAgentComplete"`); that spelling is still accepted when reading, so old session logs resume, but nothing emits it any more.

| TUI state | JSON event | Fields |
|-----------|------------|--------|
| Message rendered | `message` | `role`, `content`, `ts`, `thinking` (optional, assistant only), `extras.steered` (optional, user only; `true` for a message sent to a running turn, M45) |
| Token streamed | `token` | `delta`, `ts` |
| Thinking streamed (ephemeral) | `thinking` | `content` (a delta), `ts` |
| Tool call started | `tool_call` | `id`, `name`, `args`, `status: pending` |
| Tool output chunk (live, while the tool runs) | `tool_output` | `id`, `name`, `seq`, `chunk`, `ts` |
| Tool result | `tool_result` | `id`, `ok`, `output`, `duration_ms` |
| Approval requested | `approval_request` | `id`, `tool`, `args`, `diff` (optional; `edit`/`write`/`delete` only: `path`, `change`, `added`, `removed`, `unified`, optional `note`, optional `error`) |
| File change about to run | `diff` | `id` (tool call), `diff` (as above) |
| Approval resolved | `approval` | `id`, `decision` (allow/deny/allow-always) |
| Model asks a question | `question` | `id`, `question`, `options` (optional; each `label`, optional `description`), `allow_free_text` |
| Question resolved | `answer` | `id`, `status` (`answered`/`cancelled`/`unavailable`), `answer` (text or option label), `option` (0-based index, when an option was chosen) |
| Todo added/completed | `todo` | `id`, `title`, `done` |
| Status bar fields | `status` | `model`, `reasoning` (optional; the level in use, omitted when `default`), `provider_configured`, `tokens_in`, `cache_read_tokens` (cumulative, defaults to 0 for older events), `tokens_out`, `cost_usd`, `elapsed_ms`, `retries`, `mode`, `mcp` (optional `{servers, active, tools}`) |
| Git snapshot progress | `snapshot_progress` | `phase`, `percent`, `elapsed_ms` |
| Log line | `log` | `level`, `message` |
| Error | `error` | `code`, `message` |
| Context nearing the cap (once per level) | `context_warning` | `level` (`warning`/`critical`), `used_tokens`, `max_tokens` (estimates), `ts` |
| Model call failed and is retried | `model_call` | `retried: true`, `attempt` (0-based), `retry_limit` (optional; provider-error retries), `error`, plus timing/usage fields |
| Turn cancelled | `interrupted` | `user_initiated` |
| Context compacted | `compaction` | `strategy`, `tokens_before`, `tokens_after`, `messages_removed`, `turns_summarized`, … |
| Sub-agent finished / failed | `subagent_complete` / `subagent_error` | `subagent_id`, `summary` and `result`, or `code` and `message` |
| Config modal opened | `config_modal` | `action: "open"`, `step: 1` |
| Config step changed | `config_modal` | `action: "step"`, `step: 1-5`, `data: {provider_kind?, base_url?, api_key?, model?}` |
| Config saved | `config_saved` | `path`, `provider_kind`, `model`, `base_url` |
| Config modal closed | `config_modal` | `action: "close"`, `completed: boolean` |

The `tool_output`, `diff` and `thinking` events are ephemeral: `thinking` carries deltas of the model's reasoning while it streams and is not written to the session log; the final `message.thinking` is authoritative, and the TUI replaces the block it streamed with it. The `thinking` event is unchanged by M41. `diff` is broadcast when an `edit`/`write`/`delete` call has been allowed (and for calls that need no approval), before its `tool_call` pending event, and is not written to the session log (the `approval_request` and `tool_result` are). The TUI keeps it by tool call id and shows it on that call's row; it must not recompute the diff itself. `tool_output` events are ephemeral: emitted between `tool_call` and `tool_result` (`seq` starts at 0, in arrival order, stdout/stderr merged), capped per call, and not written to the session log. The final `tool_result.output` stays authoritative (head/tail truncated). The TUI appends chunks to the pending tool call's live output; it must not keep a parallel copy once `tool_result` arrives.

Headless mode prints identical JSON to stdout/RPC; screen readers and automation consume the canonical JSON UI.

The `question` and `answer` events (M42) are both emitted by the loop and written to the session log, unlike the ephemeral events above. A `question` pauses the loop until its `answer` arrives. Whoever answers sends only an `answer` (the TUI card, an RPC `answer` call, a JSON line on stdin in headless `prompt` mode); `unavailable` stands for "nobody can answer" (`--approval-policy auto|deny`, no answer channel) and `cancelled` for a dismissed question or a turn interrupted while it was open. Questions from sub-agents carry ids prefixed `<subagent_id>/`. The TUI keeps the question by id, shows the card, and turns the pair into the `asked:` row (§5.1); it must not synthesize answers of its own. The TUI is a renderer of this stream, not a parallel state machine.

M49 check failures are fed into the next model request as harness-generated user context; they do not add a new event type or TUI state. Passing checks add no context. The same stop-loop behavior applies in interactive, headless and RPC modes.

A steering message (M45) is a `message` event with role `user` and `extras.steered: true`, emitted and session-logged by the loop when it takes the message between iterations, never earlier: what the user typed but the loop has not taken yet is TUI state (the muted `steering` rows) and has no event, like the M44 queue. RPC clients send it with the `steer` method and see the same `message` event come back. The TUI must not render a steered message itself on `Enter`.

The `/context` command writes the shared `ContextBreakdown` as a `log` event and follows the usual session-log handling for log events. RPC and WebSocket RPC expose the same live snapshot through `context`. Counts are estimates from `TokenCounter`; instruction, memory and skills rows are components of the system prompt and are not added to its total again. M47 adds cumulative provider-reported cache-read tokens to `status`; the TUI shows that subset beside prompt and output totals, while headless/RPC receive the same field.

## 8. Design tokens

Named constants encoded in one theme file per canvas (`assets/themes/`). Changing one file re-themes the app; no visual rework.

**Colors** — `canvas.bg`, `canvas.fg`, `canvas.muted`, `canvas.border`; `semantic.ok`, `semantic.warn`, `semantic.error`, `semantic.pending`, `semantic.tool`, `semantic.system`, `semantic.user`, `semantic.assistant`, `semantic.diff_add`, `semantic.diff_remove` (the last two default to the dark values when a theme file omits them).

**Spacing** (in cells) — `unit = 1`, `gap.small = 1`, `gap.medium = 2`, `pad = 1`, `modal.pad = 2`.

**Frames** — `frame.single` (unicode box-drawing), `frame.double`, `frame.rounded`, `frame.ascii` (legacy-terminal fallback).

**Animation durations** — `dur.modal = 180 ms`, `dur.typing = 600 ms cycle`, `dur.spinner = 100 ms per frame`, `dur.badge = 150 ms`, `dur.progress = linear`.

**Layers** (z-order) — `background < pane < right-rail < status-bar < modal < question-card < command-palette`.

**Breakpoints** (cells) — `width.min = 80`, `width.comfortable = 120`, `height.min = 24`, `height.comfortable = 40`.

## 9. Implementation contract

**Tech stack:**
- TUI rendering: ratatui (Layout, Block, Paragraph, List, Table, BarChart, buffer drawing).
- Terminal I/O/input: crossterm (raw mode, alternate screen, mouse capture (click and wheel), terminal-size queries).
- Headless/RPC: same event structs serialized to JSONL/stdout; no TUI dependency in the headless binary path.
- No custom pixel painting unless ratatui cannot meet a required effect.

**Folder structure:**
- `src/ui/` — theme/tokens, layout, components, frames.
- `assets/themes/` — theme files (TOML) consumed by the UI theme module; `dark.toml` and `light.toml` ship by default.
- `src/modes/headless.rs` — JSON event emitter shared with the TUI renderer.

**Testing:**
- Snapshot tests: capture the rendered terminal buffer at fixed sizes (80×24, 120×40) and compare to golden files on every change.
- Resize tests: 80×24 → 120×40 → 40×20; regions reflow, modals re-center, scroll position preserved.
- Contrast audit: automated check that every semantic color meets its ratio target on both canvases.
- Reduced-motion test: with animations disabled, no time-dependent frame changes occur.
- Event-parity test: every TUI state transition produces the matching JSON event in headless mode.
- **Interactive flow test**: simulated keystrokes in composer → `run_turn()` invoked → events rendered → composer re-enabled → next input; verifies single-turn execution and no autonomous loop. The turn runs concurrently with the UI (the loop polls the turn between frames), so tokens stream in, approvals can be answered and Esc/Ctrl+C cancel mid-turn.
