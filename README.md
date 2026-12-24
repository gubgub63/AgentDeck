<p align="center">
  <img src="assets/AgentDeck-1024.png" alt="AgentDeck" width="96" />
</p>

<h1 align="center">AgentDeck</h1>

<p align="center">
  Native macOS desktop cockpit for local AI coding CLIs (Claude Code &amp; Codex), built with Rust and GPUI.
</p>

<p align="center">
  <img alt="macOS 13+" src="https://img.shields.io/badge/macOS-13%2B-black?logo=apple&logoColor=white" />
  <img alt="Rust" src="https://img.shields.io/badge/Rust-edition%202024-orange?logo=rust&logoColor=white" />
  <img alt="GPUI" src="https://img.shields.io/badge/UI-GPUI-0A66C2" />
  <img alt="PRs Welcome" src="https://img.shields.io/badge/PRs-welcome-brightgreen" />
</p>

<p align="center">
  <img alt="AgentDeck workspace" src="docs/screenshots/workspace.png" width="900" />
</p>

## Design Principles

- **Pure CLI wrapper** — AgentDeck adds no hidden system prompts; what you send is what the CLI receives.
- **Zero API-key / token management** — never reads or writes credentials; never writes to `~/.claude` or `~/.codex`.
- Uses your existing local Claude Code / Codex subscriptions by spawning the official CLIs.
- Works with Claude Code alone, or alongside Codex when it is on `PATH`.

App state lives under `~/Library/Application Support/AgentDeck/` (`state.json`, `settings.json`, worktrees). Protocol details: [`docs/PROTOCOLS.md`](docs/PROTOCOLS.md).

## Key Features

### Multi-project & multi-pane workspace

- Projects sidebar with searchable conversations and **project avatars**
- Split layouts: single, two, or four panes (`⌘1`–`⌘4` to focus a pane; `⌘B` toggles the sidebar)
- New Claude (`⌘N`) / New Codex (`⌘⇧N`) sessions; command palette (`⌘K`)

### Mission Control

- **Mission Control** (`⌘⇧J`) — running agents and sessions, including Claude subagents
- Attention queue (`⌘J`) — jump to the next session that needs you
- Calm avatar cues for working / needs approval / error / unread

<p align="center">
  <img src="docs/screenshots/mission-control.png" alt="AgentDeck Mission Control" width="900" />
</p>

### Master

- **Master** voice & text panel (`⌘⇧M`)
- Stacked voice-call bar + composer pill, macOS dictation, and shared live activity status

<p align="center">
  <img src="docs/screenshots/master.png" alt="AgentDeck Master" width="900" />
</p>

### Git Worktrees, Arena & Diff Audit

- One-click **isolated worktrees** for new chats
- **Arena** — parallel candidates in worktrees; a read-only judge picks the best, which then takes the good ideas of the others; Diff Compare, **Keep Winner**. The rounds follow the `arena` skill of [pstack](https://github.com/cursor/plugins/tree/main/pstack) by Lauren Tan, and every message sent to a candidate stays readable in its chat
- Fresh-session Diff Audit (**Interrogate**) — editable review prompt in a new session

### Changes, Inline Diff Review, Verify Gate & Turn Checkpoint Rewind

- **Changes** panel (`⌘⇧D`) — session / unstaged / staged / all, inline diffs, blast radius, comments
- **Verify gate** — local, non-LLM `prove-it-works` check (toggle in Settings)
- **Rewind to before turn** — restore from a turn checkpoint

### Interactive Transcript & Composer

- Tool-step rail; markdown answers with mono code blocks and **Copy code**
- Animated live activity row (project avatar in a tinted visor)
- Hover **Copy** / **Edit** on user messages; context token indicator
- `!` bash mode (runs locally, never sent to the model)
- `@` file mention, `/` slash commands, and `$` Codex skills autocomplete
- Persisted **Default Claude Model** / **Default Codex Model** in Settings (`⌘,`)

## Shortcuts

| Shortcut | Action |
| --- | --- |
| `⌘N` / `⌘⇧N` | New Claude / New Codex chat |
| `⌘K` | Command palette |
| `⌘⇧J` | Mission Control |
| `⌘J` | Next session needing attention |
| `⌘⇧M` | Master |
| `⌘⇧D` | Changes panel |
| `⌘/` | Switch model |
| `⌘.` | Cycle effort |
| `⌘,` | Settings |
| `⌘B` | Toggle sidebar |
| `⌘1`–`⌘4` | Focus pane |

## Workspace Architecture

| Crate | Role |
| --- | --- |
| `crates/app` | GPUI desktop UI (`agentdeck` binary) |
| `crates/core` | Shared session types, events/commands, worktree / Arena / Interrogate helpers |
| `crates/backend-claude` | Claude Code over stream-json stdio |
| `crates/backend-codex` | Codex `app-server` JSON-RPC over stdio |
| `crates/store` | AgentDeck state on disk; read-only load of owned CLI transcripts |
| `crates/cli` | Headless test client (`agentdeck-cli`) |

## Requirements & Quick Start

- **macOS 13+**
- Rust toolchain (edition 2024)
- `claude` and/or `codex` on `PATH` (logged in to your subscription)

```bash
# Run the app
cargo run -p agentdeck-app

# Dev / release .app bundle → target/AgentDeck.app
./scripts/bundle.sh
./scripts/bundle.sh --release

# Workspace tests
cargo test --workspace
```

## Contributing

AgentDeck is **open source**. External contributors are welcome — fork the repo and open a Pull Request.

1. **Fork** [gubgub63/MyAgentApp](https://github.com/gubgub63/MyAgentApp)
2. **Clone** your fork and create a branch: `git checkout -b my-feature`
3. Make your changes, then run `cargo test --workspace`
4. **Push** and open a Pull Request against `main`

Keep PRs focused. Prefer verifying behavior against the crates under `crates/` and the notes in [`docs/PROTOCOLS.md`](docs/PROTOCOLS.md).
