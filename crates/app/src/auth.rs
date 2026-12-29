//! Sign in / out through the official CLI subcommands only. AgentDeck never reads or writes
//! credentials or the CLIs' config directories: `claude auth login` / `codex login` do it.

use crate::i18n::t;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use agentdeck_claude::ClaudeBackend;
use agentdeck_codex::CodexBackend;
use agentdeck_core::AgentKind;
use tokio::io::AsyncReadExt as _;

const LOGIN_TIMEOUT: Duration = Duration::from_secs(180);
const LOGOUT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthAction {
    Login,
    Logout,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthOutcome {
    /// The CLI reported success (exit code 0).
    Done,
    /// The CLI needed a terminal: it was opened in Terminal.app, the user finishes there.
    OpenedTerminal,
    Failed(String),
}

fn bin(kind: AgentKind) -> PathBuf {
    match kind {
        AgentKind::Claude => ClaudeBackend::default().bin(),
        AgentKind::Codex => CodexBackend::default().resolve_bin(),
        AgentKind::Cursor | AgentKind::Copilot => {
            agentdeck_core::cli::resolve_cli(kind).unwrap_or_else(|| agentdeck_core::cli::binary_name(kind).into())
        }
    }
}

/// Subcommand arguments (subscription login, never the API console).
fn args(kind: AgentKind, action: AuthAction) -> &'static [&'static str] {
    match (kind, action) {
        (AgentKind::Claude, AuthAction::Login) => &["auth", "login", "--claudeai"],
        (AgentKind::Claude, AuthAction::Logout) => &["auth", "logout"],
        (AgentKind::Codex, AuthAction::Login) => &["login"],
        (AgentKind::Codex, AuthAction::Logout) => &["logout"],
        (AgentKind::Cursor | AgentKind::Copilot, AuthAction::Login) => &["login"],
        (AgentKind::Cursor | AgentKind::Copilot, AuthAction::Logout) => &["logout"],
    }
}

/// Run the CLI subcommand without a TTY. `Ok` on exit 0, else the CLI's last words.
async fn run_cli(kind: AgentKind, action: AuthAction) -> Result<(), String> {
    let bin = bin(kind);
    let mut child = agentdeck_core::platform::tokio_command(&bin)
        .args(args(kind, action))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("failed to spawn {} ({e})", bin.display()))?;
    let tree = agentdeck_core::platform::Tree::of(child.id(), &std::env::temp_dir());
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let timeout = if action == AuthAction::Login { LOGIN_TIMEOUT } else { LOGOUT_TIMEOUT };
    let waited = tokio::time::timeout(timeout, async {
        let (mut out, mut err) = (String::new(), String::new());
        // Drain both pipes together so a chatty stderr cannot block the child.
        tokio::join!(
            async {
                if let Some(s) = stdout.as_mut() {
                    let _ = s.read_to_string(&mut out).await;
                }
            },
            async {
                if let Some(s) = stderr.as_mut() {
                    let _ = s.read_to_string(&mut err).await;
                }
            }
        );
        (child.wait().await, out, err)
    })
    .await;
    match waited {
        Err(_) => {
            tree.kill();
            Err(t("délai dépassé", "timed out").into())
        }
        Ok((Ok(status), _, _)) if status.success() => Ok(()),
        Ok((status, out, err)) => {
            let text = if err.trim().is_empty() { out } else { err };
            let last = text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
            Err(match (last.is_empty(), status) {
                (false, _) => last,
                (true, Ok(s)) => tr!("code de sortie {}", "exit code {}", s.code().unwrap_or(-1)),
                (true, Err(e)) => e.to_string(),
            })
        }
    }
}

/// Fallback when `claude auth login` cannot run headless: a console window the user sees.
#[cfg(windows)]
async fn open_in_terminal(kind: AgentKind, action: AuthAction) -> Result<(), String> {
    use agentdeck_core::platform::windows;
    // PowerShell reads nothing inside single quotes, and runs `.cmd` shims as well as programs.
    let line = std::iter::once(bin(kind).display().to_string())
        .chain(args(kind, action).iter().map(|a| a.to_string()))
        .map(|a| format!("'{}'", a.replace('\'', "''")))
        .collect::<Vec<_>>()
        .join(" ");
    // A Windows path holds no double quote, and the arguments are ours.
    windows::open_console(windows::power_shell(), &format!("-NoLogo -NoExit -Command \"& {line}\""), None).map_err(|e| e.to_string())
}

/// Fallback when `claude auth login` cannot run headless: open it in Terminal.app.
#[cfg(not(windows))]
async fn open_in_terminal(kind: AgentKind, action: AuthAction) -> Result<(), String> {
    let line = std::iter::once(bin(kind).display().to_string())
        .chain(args(kind, action).iter().map(|a| a.to_string()))
        .map(|a| format!("'{}'", a.replace('\'', r"'\''")))
        .collect::<Vec<_>>()
        .join(" ");
    let script = std::env::temp_dir().join(format!("agentdeck-{kind}-login.command"));
    std::fs::write(&script, format!("#!/bin/zsh -l\n{line}\n")).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    }
    let status = tokio::process::Command::new("open")
        .args(["-a", "Terminal"])
        .arg(&script)
        .status()
        .await
        .map_err(|e| e.to_string())?;
    if status.success() { Ok(()) } else { Err(t("Terminal n'a pas pu être ouvert", "Terminal could not be opened").into()) }
}

/// Run login / logout for `kind`, with the provider fallbacks. Must run on the tokio runtime.
pub async fn run(kind: AgentKind, action: AuthAction) -> AuthOutcome {
    let first = run_cli(kind, action).await;
    let err = match first {
        Ok(()) => return AuthOutcome::Done,
        Err(e) => e,
    };
    if action == AuthAction::Logout || crate::usage_sync::classify_usage_error(&err) == crate::usage_sync::UnavailableKind::BinaryNotFound
    {
        return AuthOutcome::Failed(err);
    }
    match kind {
        // These may insist on a TTY: hand them to Terminal.app.
        AgentKind::Claude | AgentKind::Cursor | AgentKind::Copilot => match open_in_terminal(kind, action).await {
            Ok(()) => AuthOutcome::OpenedTerminal,
            Err(e) => AuthOutcome::Failed(format!("{err} ({e})")),
        },
        // `codex login` may insist on a TTY: use the official app-server login RPC.
        AgentKind::Codex => {
            match tokio::time::timeout(LOGIN_TIMEOUT, agentdeck_codex::login_via_app_server(bin(kind))).await {
                Ok(Ok(())) => AuthOutcome::Done,
                Ok(Err(e)) => AuthOutcome::Failed(format!("{e:#}")),
                Err(_) => AuthOutcome::Failed(t("délai dépassé", "timed out").into()),
            }
        }
    }
}
