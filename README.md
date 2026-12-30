<p align="center">
  <img src="assets/AgentDeck-1024.png" alt="AgentDeck" width="96" />
</p>

<h1 align="center">AgentDeck</h1>

<p align="center">
  Native macOS app to run Claude Code, Codex, Cursor and Copilot sessions side by side, built with Rust and GPUI.
</p>

<p align="center">
  <img alt="macOS 13+" src="https://img.shields.io/badge/macOS-13%2B-black?logo=apple&logoColor=white" />
  <img alt="Rust" src="https://img.shields.io/badge/Rust-edition%202024-orange?logo=rust&logoColor=white" />
  <img alt="GPUI" src="https://img.shields.io/badge/UI-GPUI-0A66C2" />
</p>

<p align="center">
  <img src="docs/screenshots/workspace.png" alt="A chat with Claude in AgentDeck: conversations of three projects on the left, the project card and the agent's tasks on the right" width="100%" />
</p>

AgentDeck starts the official `claude`, `codex`, `cursor-agent` and `copilot` CLIs installed on your Mac and gives them one window: projects, split chats, diffs, isolated worktrees, and a **Master** agent you can write to or call to launch and follow the others.

- **Your subscriptions, no API key.** AgentDeck never reads or stores credentials. Signing in and out goes through the CLIs.
- **No hidden prompt in your chats.** Sessions you start receive what you send, plus the tools AgentDeck gives them (its browser, the other agents) and how to use them. The Master and Arena write prompts of their own; the ones sent to agents are readable in their chats.
- **One CLI is enough.** The agents can be used alone or together; the model menu lists the ones installed. The Master's own replies need Claude Code.

The interface is in French or English. It starts in French: change it in the settings (`⌘,`), under **Langue**. This README uses the English labels. The screenshots show demo projects.

## Install

You need:

- macOS 13 or later
- a recent stable Rust toolchain (edition 2024)
- Xcode or its Command Line Tools: the build compiles Swift code for audio and speech
- `git`
- at least one of [Claude Code](https://docs.claude.com/en/docs/claude-code), [Codex](https://github.com/openai/codex), [Cursor CLI](https://cursor.com/cli) and [GitHub Copilot CLI](https://github.com/github/copilot-cli), signed in (you can also sign in from the app with `/login`)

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

1. Add a project folder with the **+** folder button in the sidebar, next to the planets of your projects.
2. Write your first message. `⌘N` opens a new chat with Claude, `⌘⇧N` with Codex; the model menu switches between them. The agent starts when you send.
3. Choose the model, effort and permission mode in the composer, then write. `Enter` sends, `Shift+Enter` adds a line. While the agent works, your message waits and leaves when the turn ends; stopping the agent puts it back in the composer.

| Permission mode | Effect |
| --- | --- |
| **Ask** (default) | Asks before edits and commands |
| **Auto edit** | Edits files without asking |
| **Plan** | Plans without changing anything |
| **Allow all** | Edits and runs commands without asking |

## Features

### Chats

- Up to four panes on screen, split side by side or stacked; close a pane and its chat goes on in the sidebar, or show it alone
- Each project has its own planet; click it to list only its conversations
- Conversations started in AgentDeck are listed in the sidebar and can be resumed; history from the CLIs is not imported
- Copy or edit a sent message; editing restores the files from that turn's checkpoint, when there is one, and sends the message again
- **Restore files from before this turn** puts the files back as they were before a turn, without moving `HEAD` or touching the stash
- Image attachments and dictation; images and videos mentioned in a chat open inside the app
- Context tokens in the composer, subscription limits at the bottom of the sidebar

In the composer:

| Type | To |
| --- | --- |
| `/` | Run a command, custom command or skill (`/help` lists them) |
| `@` | Mention a project file, or an agent and its model |
| `$` | Use a Codex skill |
| `!` | Run a shell command locally, without sending it to the model |

AgentDeck handles these commands itself: `/login`, `/logout`, `/usage`, `/status`, `/new`, `/clear`, `/model`, `/permissions`, `/plan`, `/allow-all`, `/auto-edit`, `/settings`, `/theme`, `/diff` and `/help`. Commands that only exist in the CLIs' interactive terminal are not sent.

### Master

<p align="center">
  <img src="docs/screenshots/master.png" alt="The Master page: a request on the left, the agents at work around the Master on the right" width="100%" />
</p>

Open it with `⌘⇧M` and tell it what you want, in writing or in a voice call. It writes the briefs, launches Claude or Codex agents in your projects, passes on your messages and reports when they finish.

- **Voice calls** are in the language of the app, with Apple's speech recognition and the macOS `say` voices. You can cut the Master off while it speaks.
- **Simple orders cost no tokens**: status, stop, approve, refuse, or "tell agent 2 to…" are handled locally. Other requests make one `claude` call, within a daily token cap (50k by default) that covers the Master's own calls, not its agents.
- **Up to eight agents work at once**; further tasks wait.
- **Ask for an isolated copy** and the agent works in a worktree, merged once the project's checks pass. You can also name a branch, model or effort.
- **It tells you what is left for you to do**: when an agent needs something from you, the Master's report starts with it.
- **It remembers its work** after a restart: the last four exchanges and the last eight finished tasks.

> [!WARNING]
> Agents launched by the Master run with every permission (**Allow all**) and, by default, directly in your project folder. Their brief tells them not to commit, push or deploy unless you asked, but that is an instruction, not a technical barrier.

### Mission Control

<p align="center">
  <img src="docs/screenshots/mission-control.png" alt="Mission Control: one session at work, another waiting for an approval" width="100%" />
</p>

`⌘⇧J` shows every open session and running Claude subagent. Approvals can be answered from there or from the bottom of the sidebar. `⌘J` jumps to the next session that needs you.

### Worktrees and Arena

<p align="center">
  <img src="docs/screenshots/arena.png" alt="An Arena with three candidates: the judge picked A" width="100%" />
</p>

Both need a Git repository.

- **Worktree**, under the message field of a new chat, starts it in an isolated checkout. **Apply** merges its work into your branch; **Clean up** closes the session and removes the worktree.
- **Arena**, at the bottom of the sidebar or with `@arena` in a message, gives the same task to two or three agents, each in its own worktree. A read-only judge picks the best result, which then takes the good ideas of the others. You compare the diffs and choose which one to keep: it is merged and the other candidates are removed. The rounds follow the `arena` skill of [pstack](https://github.com/cursor/plugins/tree/main/pstack) by Lauren Tan.

### Several agents on one task

An agent can hand part of its work to another one, from any provider: ask for it in your message ("have Codex review this"). Type `@` and the start of a name (`@codex`, `@opus`) to choose the agent and the model yourself: it becomes a chip with the logo of the provider. The first agent goes on working, and gets the reports when they are done. Each helper is a real conversation, with at most the permissions of the one that started it. A line above the message box shows them with the logo of their provider; click one to open it. Stopping the conversation stops its helpers. This applies to new conversations.

### The card and the side panel

A card floats at the top right of the chats: the branch, the changes, the pull request, the tests, the dev servers the agent started, the agent's tasks and its helpers. It also opens the folder in your editor, and the side panel described below.

**Changes** (`⌘⇧D`) holds the diffs.

**Files** (`⌘⇧E`) is the file tree of the project, with a search. A file opens beside the tree, read-only, and follows what the agent writes. A right click names it in your message, copies its path or shows it in the Finder.

**Terminal** (`⌘⇧T`) is your shell, in the folder of the conversation (its worktree if it has one). You can open several; they keep running while the panel is closed and stop when you quit the app. `⌘`-click opens an address, in the built-in browser when it is local. Selected text can be attached to your message. The emulation is done by [`alacritty_terminal`](https://crates.io/crates/alacritty_terminal).

**Browser** (`⌘⇧B`) is a web page beside the chat, to try the site you are building. It lists the dev servers the agent started, shows a page at phone, tablet or computer width, and has a console. You can point at an element or attach a picture of the page to your next message.

Agents can use that same page: open an address, read it, click, type, take a picture, check the console. Reading and opening a local address are free; clicking, typing, running a script or opening another site follow the chat's permission level. This can be turned off in the settings, and applies to new conversations.

### iPhone

A companion iPhone app follows the agents working on your Mac: the chats as they are written, the approvals and questions waiting for you, what each agent is doing with its tasks and helpers, and the pages of the dev servers they started. You can answer, stop an agent or start a new conversation. The Mac must be on, with AgentDeck open. The Master, Arena and the terminal stay on the Mac, and there are no push notifications yet.

Access is off by default. Turn it on in the settings, under **Phone**, then scan the code with the iPhone. The two talk directly over an encrypted connection, with no server in between. A paired phone can start agents and approve commands on your Mac: the same page lists the phones and removes one. Away from home, both devices need to be on the same private network, for example with [Tailscale](https://tailscale.com).

The app is not on the App Store. To install it from Xcode (iOS 17 or later):

1. Create `apps/ios/Signing.local.xcconfig` (ignored by git) with your team and an identifier of your own:

   ```
   DEVELOPMENT_TEAM = ABCDE12345
   PRODUCT_BUNDLE_IDENTIFIER_BASE = com.you.agentdeck
   ```

2. Open `apps/ios/AgentDeck.xcodeproj`, choose your iPhone and press Run.

With a free Apple account, the app has to be installed again every 7 days.

### Reviewing changes

<p align="center">
  <img src="docs/screenshots/changes.png" alt="The Changes panel beside a finished chat, with the diff of a file" width="100%" />
</p>

- **Changes** (`⌘⇧D`) shows session, unstaged, staged or all changes, with inline diffs, comments to send to the composer, and per-file revert.
- **Publish** (`⌘⇧P`) commits the files you tick, pushes the branch and opens a pull request, stopping at the step you choose. A pull request started from the default branch gets a branch of its own. Files that look like secrets (`.env`, keys) start unticked, and nothing is ever force-pushed. Pull requests need the [GitHub CLI](https://cli.github.com), signed in.
- **Audit the diff** opens a new session with a review prompt you can edit before sending.
- **Verify** runs the project's tests locally, without a model. It also runs after a turn when the working tree has changes. The command is detected (`cargo test`, `pnpm test`, `npm test`, `pytest` or `go test ./...`) or set per project. A failure can be added to your next message.

### Settings

`⌘,` opens the settings: language, color theme, background opacity, message color, default models, Master (model, voice, speed, interruptions, daily cap), verification, browser for the agents, phone access and desktop notifications.

## Shortcuts

| Shortcut | Action |
| --- | --- |
| `⌘N` / `⌘⇧N` | New Claude / Codex chat |
| `⌘K` | Command palette: actions, projects, conversations |
| `⌘⇧M` | Master |
| `⌘⇧J` | Mission Control |
| `⌘J` | Next session that needs you |
| `⌘⇧D` | Changes panel |
| `⌘⇧E` | Files |
| `⌘⇧T` | Terminal |
| `⌘⇧B` | Browser (`⌘L` address, `⌘R` reload) |
| `⌘⇧P` | Commit, push, pull request |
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
| `AGENTDECK_CURSOR_BIN` | Path to the `cursor-agent` binary, instead of the one on `PATH` |
| `AGENTDECK_COPILOT_BIN` | Path to the `copilot` binary, instead of the one on `PATH` |
| `AGENTDECK_STATE` | Path of the state file, instead of `state.json` |
| `AGENTDECK_WORKTREES` | Folder for the worktrees |

## Development

| Crate | Role |
| --- | --- |
| `crates/app` | Desktop app (`agentdeck` binary) |
| `crates/core` | Shared session types, worktrees, Arena and diff audit |
| `crates/backend-claude` | Claude Code over stream-json stdio |
| `crates/backend-codex` | Codex `app-server` over JSON-RPC stdio |
| `crates/backend-acp` | Cursor and Copilot over the Agent Client Protocol |
| `crates/store` | State on disk, read-only access to CLI transcripts |
| `crates/voice-io` | Audio engine for voice calls (Swift bridge) |
| `crates/remote` | Encrypted link between the Mac and the iPhone |
| `apps/ios` | iPhone app (SwiftUI) |
| `crates/cli` | Headless test client (`agentdeck-cli`) |

```bash
cargo test --workspace                     # all tests
cargo test -p agentdeck-app master_trial   # Master end to end, with fake agents (no tokens)

# One session from the terminal (uses your subscription)
cargo run -p agentdeck-cli -- --agent claude --prompt "Explain this project"
```

The code is mapped in [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) and the CLI protocols are described in [`docs/PROTOCOLS.md`](docs/PROTOCOLS.md).

Contributions are welcome: fork the repository, keep the change focused, run `cargo test --workspace` and open a pull request against `main`.
