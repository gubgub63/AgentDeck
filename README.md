<p align="center">
  <img src="assets/AgentDeck-1024.png" alt="AgentDeck" width="96" />
</p>

<h1 align="center">AgentDeck</h1>

<p align="center">
  Native macOS app to run Claude Code and Codex sessions side by side, built with Rust and GPUI.
</p>

<p align="center">
  <img alt="macOS 13+" src="https://img.shields.io/badge/macOS-13%2B-black?logo=apple&logoColor=white" />
  <img alt="Rust" src="https://img.shields.io/badge/Rust-edition%202024-orange?logo=rust&logoColor=white" />
  <img alt="GPUI" src="https://img.shields.io/badge/UI-GPUI-0A66C2" />
</p>

AgentDeck starts the official `claude` and `codex` CLIs installed on your Mac and gives them one window: projects, split chats, diffs, isolated worktrees, and a **Master** agent you can write to or call to launch and follow the others.

- **Your subscriptions, no API key.** AgentDeck never reads or stores credentials. Signing in and out goes through the CLIs.
- **No hidden prompt in your chats.** Sessions you start receive what you send. The Master and Arena write prompts of their own; the ones sent to agents are readable in their chats.
- **One CLI is enough.** Claude Code and Codex can be used alone or together. The Master's own replies need Claude Code.

The interface is in French; this README gives the on-screen labels where they help.

## Install

You need:

- macOS 13 or later
- a recent stable Rust toolchain (edition 2024)
- Xcode or its Command Line Tools: the build compiles Swift code for audio and speech
- `git`
- [Claude Code](https://docs.claude.com/en/docs/claude-code) and/or [Codex](https://github.com/openai/codex), signed in (you can also sign in from the app with `/login`)

```bash
git clone https://github.com/gubgub63/MyAgentApp.git
cd MyAgentApp
./scripts/bundle.sh --release
open target/AgentDeck.app
```

Without `--release`, the script makes a debug build. It signs the app with your first "Apple Development" identity, or ad hoc if there is none; set `AGENTDECK_SIGN_ID` to choose another. With an ad hoc signature, macOS may ask for microphone access again after a rebuild.

For development, `cargo run -p agentdeck-app` starts the app without a bundle. Desktop notifications only work from the bundle.

macOS asks for permission to use the microphone and speech recognition (dictation, voice calls) and to send notifications.

## First steps

1. Add a project folder with the **+** folder button next to **Projets**.
2. Start a chat with `⌘N` (Claude) or `⌘⇧N` (Codex).
3. Choose the model, effort and permission mode in the composer, then write. `Enter` sends, `Shift+Enter` adds a line.

| Permission mode | Effect |
| --- | --- |
| **Demander** (default) | Asks before edits and commands |
| **Édition auto** | Edits files without asking |
| **Plan** | Plans without changing anything |
| **Tout autoriser** | Edits and runs commands without asking |

## Features

### Chats

- Up to four panes on screen, split side by side or stacked
- Conversations started in AgentDeck are listed by project and can be resumed; history from the CLIs is not imported
- Copy or edit a sent message; editing restores the files from that turn's checkpoint, when there is one, and sends the message again
- **Restaurer les fichiers avant ce tour** puts the files back as they were before a turn, without moving `HEAD` or touching the stash
- Image attachments and dictation; images and videos mentioned in a chat open inside the app
- Context tokens in the composer, subscription limits at the bottom of the sidebar

In the composer:

| Type | To |
| --- | --- |
| `/` | Run a command, custom command or skill (`/help` lists them) |
| `@` | Mention a project file |
| `$` | Use a Codex skill |
| `!` | Run a shell command locally, without sending it to the model |

AgentDeck handles these commands itself: `/login`, `/logout`, `/usage`, `/status`, `/new`, `/clear`, `/model`, `/permissions`, `/plan`, `/allow-all`, `/auto-edit`, `/settings`, `/theme`, `/diff` and `/help`. Commands that only exist in the CLIs' interactive terminal are not sent.

### Master

Open it with `⌘⇧M` and tell it what you want, in writing or in a voice call. It writes the briefs, launches Claude or Codex agents in your projects, passes on your messages and reports when they finish.

- **Voice calls** are in French, with Apple's speech recognition and the macOS `say` voices. You can cut the Master off while it speaks.
- **Simple orders cost no tokens**: status, stop, approve, refuse, or "dis à l'agent 2 de…" are handled locally. Other requests make one `claude` call, within a daily token cap (50k by default) that covers the Master's own calls, not its agents.
- **Up to eight agents work at once**; further tasks wait.
- **Ask for an isolated copy** and the agent works in a worktree, merged once the project's checks pass. You can also name a branch, model or effort.

> [!WARNING]
> Agents launched by the Master run with every permission (**Tout autoriser**) and, by default, directly in your project folder. Their brief tells them not to commit, push or deploy unless you asked, but that is an instruction, not a technical barrier.

### Mission Control

`⌘⇧J` shows every open session and running Claude subagent. Approvals can be answered from there. `⌘J` jumps to the next session that needs you.

### Worktrees and Arena

Both need a Git repository.

- **Worktree** starts a chat in an isolated checkout. **Appliquer** merges its work into your branch; **Nettoyer** closes the session and removes the worktree.
- **Arena** gives the same task to two or three agents, each in its own worktree. A read-only judge picks the best result, which then takes the good ideas of the others. You compare the diffs and choose which one to keep: it is merged and the other candidates are removed. The rounds follow the `arena` skill of [pstack](https://github.com/cursor/plugins/tree/main/pstack) by Lauren Tan.

### Reviewing changes

- **Modifications** (`⌘⇧D`) shows session, unstaged, staged or all changes, with inline diffs, comments to send to the composer, and per-file revert.
- **Auditer le diff** opens a new session with a review prompt you can edit before sending.
- **Vérifier** runs the project's tests locally, without a model. It also runs after a turn when the working tree has changes. The command is detected (`cargo test`, `pnpm test`, `npm test`, `pytest` or `go test ./...`) or set per project. A failure can be added to your next message.

### Settings

`⌘,` opens the settings: color theme, message color, default models, Master (model, voice, speed, interruptions, daily cap), verification and desktop notifications.

## Shortcuts

| Shortcut | Action |
| --- | --- |
| `⌘N` / `⌘⇧N` | New Claude / Codex chat |
| `⌘K` | Command palette: actions, projects, conversations |
| `⌘⇧M` | Master |
| `⌘⇧J` | Mission Control |
| `⌘J` | Next session that needs you |
| `⌘⇧D` | Changes panel |
| `⌘/` | Switch model |
| `⌘.` | Next effort level |
| `⌘1`–`⌘4` | Focus a pane |
| `⌘B` | Show or hide the sidebar |
| `⌘,` | Settings |
| `⌘Q` | Quit |

## Data and configuration

AgentDeck keeps its data in `~/Library/Application Support/AgentDeck/`: projects and conversations (`state.json`), settings (`settings.json`) and the worktrees. The CLIs keep the transcripts in their own folders, which AgentDeck only reads. Deleting a conversation in AgentDeck does not delete its CLI transcript.

| Variable | Purpose |
| --- | --- |
| `AGENTDECK_CLAUDE_BIN` | Path to the `claude` binary, instead of the one on `PATH` |
| `AGENTDECK_CODEX_BIN` | Path to the `codex` binary, instead of the one on `PATH` |
| `AGENTDECK_STATE` | Path of the state file, instead of `state.json` |
| `AGENTDECK_WORKTREES` | Folder for the worktrees |

## Development

| Crate | Role |
| --- | --- |
| `crates/app` | Desktop app (`agentdeck` binary) |
| `crates/core` | Shared session types, worktrees, Arena and diff audit |
| `crates/backend-claude` | Claude Code over stream-json stdio |
| `crates/backend-codex` | Codex `app-server` over JSON-RPC stdio |
| `crates/store` | State on disk, read-only access to CLI transcripts |
| `crates/voice-io` | Audio engine for voice calls (Swift bridge) |
| `crates/cli` | Headless test client (`agentdeck-cli`) |

```bash
cargo test --workspace                     # all tests
cargo test -p agentdeck-app master_trial   # Master end to end, with fake agents (no tokens)

# One session from the terminal (uses your subscription)
cargo run -p agentdeck-cli -- --agent claude --prompt "Explain this project"
```

The CLI protocols are described in [`docs/PROTOCOLS.md`](docs/PROTOCOLS.md).

Contributions are welcome: fork the repository, keep the change focused, run `cargo test --workspace` and open a pull request against `main`.
