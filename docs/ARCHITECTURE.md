# Architecture

A map for someone opening the code for the first time. The README covers what the app does; this file covers where things live.

## The big picture

AgentDeck never talks to a model itself. It starts the official CLI of an agent (`claude`, `codex`, `cursor-agent`, `copilot`), already signed in, and exchanges messages with it over stdio. The rest is a GPUI window around those sessions.

```
 GPUI window (crates/app)
   Workspace ── ChatPane ── Transcript ◄── AgentEvent ──┐
        │                                              │
        └── Command ──► SessionHandle (crates/core) ───┤
                                                       ▼
                       backend-claude | backend-codex | backend-acp ──► CLI process
```

- A backend implements `AgentBackend` (`crates/core/src/lib.rs`). `start` spawns the CLI and returns a `SessionHandle`: a channel of `Command`s going in and a channel of `AgentEvent`s coming out.
- Each backend translates its own protocol (`docs/PROTOCOLS.md`) into the shared `AgentEvent`s. Nothing above the backends knows which protocol is used.
- The app picks the backend in `session::start_backend` and runs everything on one tokio runtime (`session::runtime`). GPUI keeps the UI thread; blocking work goes to the background executor.

## Crates

| Crate | What lives there |
| --- | --- |
| `core` | Shared types (`AgentKind`, `SessionConfig`, `Command`, `AgentEvent`), git worktrees (`worktree.rs`), Arena lifecycle (`arena.rs`), the diff audit prompt (`interrogate.rs`), which CLIs are installed (`cli.rs`) |
| `backend-claude` | `claude` over stream-json (`parse.rs` turns lines into events), slash-command completions, usage limits |
| `backend-codex` | `codex app-server` over JSON-RPC (`rpc.rs`, `driver.rs`, `mapping.rs`), extras such as skills and rate limits |
| `backend-acp` | Cursor and Copilot over the Agent Client Protocol |
| `store` | `state.json` (projects, conversations) and read-only loading of the CLIs' own transcripts |
| `voice-io` | One `AVAudioEngine` for voice calls. Swift code in `swift/`, built by `build.rs`; `stub.rs` stands in outside macOS |
| `cli` | `agentdeck-cli`, a terminal client to try a backend without the UI |
| `app` | The desktop app, described below |

## The app crate

`crates/app/src/main.rs` lists every module. Each file starts with a `//!` line saying what it is. By area:

**Shell and layout**
`workspace` (root view: projects, panes, focus, routes sidebar actions), `tiles` (grid of panes), `sidebar`, `side` (right panel hosting changes, files, terminal and browser), `card`, `palette` (`⌘K`), `mission` (Mission Control), `settings` / `settings_page`, `theme`, `icons`, `ui/` (shared widgets).

**One chat**
`chat_pane` is the big one: state, composer and pane chrome for one conversation. It owns a `session::Transcript` (the model built from events) and draws it with `messages` and `transcript`. Around it: `slash`, `completion`, `mention`, `ask` (questions from the agent), `activity` and `working` (what the agent is doing), `bash` (`!` lines), `dictation`, `images`, `user_message`, `checkpoint` (rewind to before a turn).

**Several agents on one task**
`delegate` (an agent hands work to another), `crew` / `crew_view`, `running`, `attention` (which session needs the user), `pstack/` (Arena: two or three worktrees, a judge, a winner).

**Master**
The conductor agent. `master` decides what to do (locally when it can, otherwise one `claude` call), `master_run` carries it out, `master_jobs` follows each delegated task up to its merge, `master_memory` persists the last exchanges, `master_panel` is the page. Voice calls: `call` (pure state machine), `turn` (voice activity and turn-taking), `audio_dsp`, `call_audio`, `listen` (speech recognition), `tts` and `voice` (`say`), `call_view`, `master_call`. `master_trial` holds the end-to-end tests.

**Git and review**
`git`, `changes` (Changes tab), `diff_notes`, `summary`, `ship` / `ship_panel` (commit, push, pull request), `verify` / `verify_panel` (local test run).

**Panels with their own folder**
`browser/` (WebKit page and the bridge that lets agents use it), `terminal/` (alacritty emulation).

**Plumbing**
`i18n` (see below), `env` (login-shell `PATH` for launches from Finder), `data` (panic-safe store calls), `history`, `usage` / `usage_sync`, `notify`, `auth`, `files`, `media_viewer`, `avatar`.

## Conventions worth knowing

- **Two languages in the source.** Visible text is written once in French and once in English at the place it is used: `t("Réglages", "Settings")`, or `tr!("{n} fichiers", "{n} files")` when it has values. French is the first argument. `mod i18n` comes first in `main.rs` because the other modules use `tr!`.
- **Pure logic apart from GPUI.** Files such as `slash`, `usage_sync`, `call`, `turn`, `transcript` and `audio_dsp` use no GPUI, so their tests stay fast. Keep new logic in that style when it can be.
- **macOS first, other platforms compile.** `speech_stub`, `browser/fake.rs` and `voice-io/src/stub.rs` let the project build and test without Apple frameworks. They are not real features.
- **No credentials.** Signing in and out goes through the CLIs (`auth`); AgentDeck never reads tokens.

## Building and testing

```bash
cargo build --workspace
cargo test --workspace
cargo test -p agentdeck-app master_trial   # Master end to end, fake agents, no tokens
cargo clippy --workspace --all-targets
./scripts/bundle.sh [--release]             # builds target/AgentDeck.app
```

Prefer `master_trial` over the real app to check Master changes, and add a scenario there for new behavior. A new test process should have a hard time limit.

## Data on disk

`~/Library/Application Support/AgentDeck/` holds `state.json`, `settings.json` and the worktrees (paths and overrides in the README). `docs/fixtures/` holds recorded CLI output used by the backend tests; `docs/plans/` holds the design notes of the Master voice call (in French).
