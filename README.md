<p align="center">
  <img src="assets/logo-okeanos.webp" alt="okeanos" width="160">
</p>

<h1 align="center">okeanos</h1>

<p align="center">
  A coding agent for your terminal, with your choice of models and control over its actions.
</p>

Give okeanos a task in your repository: it can explore code, edit files and run commands while you follow along. Use it interactively in the TUI or connect it to scripts and editors through its headless interfaces.

Under the hood, its model-agnostic [agent harness](docs/architecture.md) coordinates the model, tools, permissions and session state.

> **Status:** early and fast-moving (v0.x). Interfaces, config keys and the event schema may change between releases.

## Demo

Run tasks in parallel TUI tabs, create an isolated Git worktree, and switch between sessions while the agent keeps working.

https://github.com/user-attachments/assets/506ce8cc-fb45-4c84-bef4-67f07d82de92

*43-second demo; waiting periods shortened.*

## Why okeanos

- **Your models.** Connect OpenAI-compatible endpoints (such as OpenRouter), Anthropic, OpenAI or Google. Tiered prompts and text-based tool calling also support weaker and local models.
- **Parallel sessions.** Run independent tasks in TUI tabs, even while you switch between them. New Git tabs default to isolated worktrees.
- **Control over changes.** Privileged actions go through a permission policy, and Git snapshots enable `/undo` and `/redo`. Outside a Git repository, opt in with `[snapshots] enabled = true` or `--snapshots`.
- **Visible limits and history.** A hard context cap fails clearly rather than truncating silently; an optional budget caps estimated session cost. Resume, replay or export JSONL session logs.
- **One binary, multiple interfaces.** Use the terminal TUI, headless/RPC modes for automation, or ACP for editors. Extend the agent with MCP servers, skills, hooks and sub-agents.

## Install

### npm

Requires 64-bit Node.js 20 or later. npm installs the matching release binary for Linux x86_64/ARM64, macOS x86_64/ARM64 or Windows x86_64:

```sh
npm install -g okeanos
okeanos --version
```

npm installs the matching prebuilt binary as a platform-specific dependency; no compiler or install script is needed. npm's global bin directory must be on your `PATH`. To update, run `npm install -g okeanos@latest`; use `npm install -g okeanos@<version>` to pin a version. Optional dependencies must be enabled.

### Install script

The script downloads the latest release for your platform, verifies it against `SHA256SUMS.txt` and installs it. Linux and macOS (installs to `~/.local/bin`):

```sh
curl -fsSL https://raw.githubusercontent.com/edu-diez/okeanos/main/scripts/install.sh | sh
```

Windows PowerShell (installs to `%LOCALAPPDATA%\Programs\okeanos\bin` and adds it to your user `PATH`):

```powershell
irm https://raw.githubusercontent.com/edu-diez/okeanos/main/scripts/install.ps1 | iex
```

Set `OKEANOS_VERSION` (e.g. `v0.33.0`) to pin a release and `OKEANOS_INSTALL_DIR` to change the destination. Re-run the script to upgrade. Prefer to read it first? It's in [`scripts/`](scripts/).

### Prebuilt binaries

To install by hand, download the archive for your platform from the [latest release](https://github.com/edu-diez/okeanos/releases/latest):

| Platform | Asset |
|---|---|
| Linux x86_64 (glibc) | `okeanos-x86_64-unknown-linux-gnu.tar.gz` |
| Linux x86_64 (static) | `okeanos-x86_64-unknown-linux-musl.tar.gz` |
| Linux ARM64 (static) | `okeanos-aarch64-unknown-linux-musl.tar.gz` |
| macOS Apple Silicon | `okeanos-aarch64-apple-darwin.tar.gz` |
| macOS Intel | `okeanos-x86_64-apple-darwin.tar.gz` |
| Windows x86_64 | `okeanos-x86_64-pc-windows-msvc.zip` |

Each archive contains the `okeanos` binary, `LICENSE` and `README.md`. The release also includes `SHA256SUMS.txt`. On Linux and macOS:

```sh
sha256sum -c --ignore-missing SHA256SUMS.txt   # use `shasum -a 256 -c` on macOS
tar -xzf okeanos-<target>.tar.gz
mv okeanos-<target>/okeanos ~/.local/bin/
okeanos --version
```

On Windows, unzip the archive and put `okeanos.exe` somewhere on your `PATH`.

Prebuilt binaries include the optional `rpc`, `mcp`, `otel` and `markdown` features.

### From source

Requires the Rust toolchain pinned in [`rust-toolchain.toml`](rust-toolchain.toml).

```sh
git clone https://github.com/edu-diez/okeanos
cd okeanos
cargo install --path . --features "rpc mcp otel markdown"
```

Without `--features`, only the defaults (`tui`, `config-file`, `markdown`) are built.

## Quick start

```sh
okeanos init     # write a default okeanos.toml
okeanos doctor   # check config, API keys and dependencies
```

Minimal `~/.config/okeanos/config.toml`:

```toml
[model]
name = "openrouter/openai/gpt-4o-mini"

[providers.openrouter]
kind = "openai-compatible"
base_url = "https://openrouter.ai/api/v1"
api_key = "{env:OPENROUTER_API_KEY}"
# Optional: route only this provider's chat, streaming, and model-list traffic.
# socks5_proxy = "socks5://127.0.0.1:1080"
```

`providers.<name>.socks5_proxy` accepts only `socks5://` or `socks5h://` URLs. It affects that provider's model requests and model listing only; web fetching, MCP, telemetry, and catalog discovery remain direct. Every model selection uses `<configured-provider>/<provider-local-id>`. For older configs, rename `[provider]` to `[providers.default]` and prefix the model name with `default/`.

Secrets are referenced with `{env:VAR}` or `{file:path}` and never stored in the file.

```sh
export OPENROUTER_API_KEY=...
okeanos "refactor the auth module"     # one-shot task in the TUI
okeanos --interactive                  # interactive session
okeanos --headless "fix the failing tests"   # JSON events, no TUI (CI, scripts)
okeanos --resume <session-id>          # continue a previous session
```

Run `okeanos --help` for the full flag list.

## Usage notes

| Want to… | Use |
|---|---|
| Open the TUI command palette | `Ctrl+P` |
| Create, switch or close a TUI tab | `Ctrl+N`, `Ctrl+Tab` (or `/tabs`), `Ctrl+W` |
| Restore an earlier session in the TUI | `/sessions` when the current tab is idle |
| Change provider or model in the TUI | `/provider`, `/model` |
| Inspect or compact the context | `/context`, `/compact` |
| Steer a running turn or queue the next prompt | `Enter` or `Alt+Enter` in the TUI composer |
| Cancel the current turn or quit | `Esc` or `Ctrl+C` (outside dialogs); `Ctrl+Q` quits the TUI |
| Undo or redo the agent's last change | `/undo`, `/redo` (auto-enabled in git repos; otherwise `[snapshots] enabled = true` or `--snapshots`) |
| See the plan and logs | `/todos`, `/logs` |
| List, inspect or replay sessions | `okeanos sessions`, `stats`, `export`, `replay` |
| Trust a project's config and MCP servers | `okeanos trust` |
| Drive it from an editor | `okeanos --acp` |
| Drive it from your own program | `okeanos --rpc` or `--headless` |

TUI tabs run independently, including while unfocused. In a Git project, a new tab defaults to a persistent isolated worktree starting at `HEAD`; uncommitted and ignored files are not copied. You can explicitly use a shared checkout instead, but concurrent edits can conflict. Closing a tab preserves its worktree by default; optional cleanup refuses dirty worktrees.

By default, session logs are stored in the user's data directory, outside the project. Set `OKEANOS_SESSIONS_DIR` to choose another location.

Project-local config (`okeanos.toml`, `.mcp.json`, `.okeanos/agents/*.toml`) is only honored after `okeanos trust`.

## Configuration

Global config lives at `~/.config/okeanos/config.toml`; a project `okeanos.toml` (searched up to the git root) overrides it. See [docs/architecture.md](docs/architecture.md) and [docs/design/product-spec.md](docs/design/product-spec.md) for providers, policies, hooks, MCP servers and skills.

## Documentation

Start at the [docs index](docs/README.md).

| Doc | Contents |
|---|---|
| [architecture](docs/architecture.md) | Module layout, control flow, security model |
| [product spec](docs/design/product-spec.md) | Vision, requirements, user stories |
| [TUI design](docs/design/tui-design.md) | Visual design and event-stream map |
| [roadmap](docs/roadmap.md) | Milestones and versioning |
| [CHANGELOG](CHANGELOG.md) | Release history |
| [CONTRIBUTING](CONTRIBUTING.md) | How to contribute |
| [AGENTS](AGENTS.md) | Guidance for AI agents working on this repo |

## Development

```sh
just check          # fmt + clippy + test
just build          # release build
```

Without `just`: `cargo fmt --check && cargo clippy -- -D warnings && cargo test`.

## License

[AGPL-3.0-or-later](LICENSE). If you run a modified version as a network service, you must offer its source to the users of that service.
