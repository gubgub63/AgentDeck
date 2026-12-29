//! Startup environment for launches outside a terminal (Finder, Dock, Spotlight).
//!
//! `launchd` hands `AgentDeck.app` a minimal `PATH` (`/usr/bin:/bin:/usr/sbin:/sbin`), so
//! `claude` / `codex` installed by Homebrew, npm or the official installers are not found.
//! We ask the user's login shell for its `PATH` (and a few agent variables) and merge it.

use std::io::Read as _;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Agent variables copied from the login shell when the app does not have them.
const AGENT_VARS: [&str; 2] = ["CLAUDE_CONFIG_DIR", "CODEX_HOME"];

/// Append the entries of `extra` that `current` lacks. Order is preserved, empty entries and
/// duplicates are dropped.
pub fn merge_path(current: &str, extra: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for entry in current.split(':').chain(extra.split(':')) {
        let entry = entry.trim();
        if !entry.is_empty() && !out.contains(&entry) {
            out.push(entry);
        }
    }
    out.join(":")
}

/// Usual install locations of CLI tools on macOS that exist on this machine.
fn standard_paths(home: Option<&str>) -> Vec<String> {
    let mut paths = vec!["/opt/homebrew/bin".to_string(), "/usr/local/bin".to_string()];
    if let Some(home) = home.filter(|h| !h.is_empty()) {
        for rel in [".local/bin", ".cargo/bin", ".npm-global/bin"] {
            paths.push(format!("{home}/{rel}"));
        }
    }
    paths.into_iter().filter(|p| std::path::Path::new(p).is_dir()).collect()
}

/// `PATH` and agent variables printed by the login shell, NUL separated.
fn login_shell_env(timeout: Duration) -> Option<Vec<String>> {
    let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/zsh".into());
    let script = format!(
        "printf '%s\\0' \"$PATH\" {}",
        AGENT_VARS.iter().map(|v| format!("\"${{{v}-}}\"")).collect::<Vec<_>>().join(" ")
    );
    let mut child = Command::new(shell)
        .args(["-lc", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < timeout => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    Some(out.split('\0').map(str::to_string).collect())
}

/// Hydrate `PATH` and missing agent variables. Call first thing in `main`, before any thread
/// is spawned. Never blocks more than ~2 s; a failing shell only loses its extra entries.
pub fn hydrate() {
    let current = std::env::var("PATH").unwrap_or_default();
    let home = std::env::var("HOME").ok();
    // A terminal launch already has the user's environment; skip the shell round trip.
    let from_shell = if std::env::var_os("TERM").is_some() { None } else { login_shell_env(Duration::from_secs(2)) };
    let shell_path = from_shell.as_ref().and_then(|v| v.first().cloned()).unwrap_or_default();
    let merged = merge_path(&merge_path(&current, &shell_path), &standard_paths(home.as_deref()).join(":"));
    // SAFETY: called at the very start of `main`, before the runtime or any other thread exists.
    unsafe {
        // Inherited by every agent and what it starts.
        std::env::set_var(crate::browser::servers::MARK, "1");
        if merged != current {
            std::env::set_var("PATH", &merged);
        }
        if let Some(values) = &from_shell {
            for (name, value) in AGENT_VARS.iter().zip(values.iter().skip(1)) {
                if std::env::var_os(name).is_none() && !value.is_empty() {
                    std::env::set_var(name, value);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_path_deduplicates_and_preserves_order() {
        let launchd = "/usr/bin:/bin:/usr/sbin:/sbin";
        let shell = "/opt/homebrew/bin:/usr/bin:/Users/enzo/.local/bin::/bin:/opt/homebrew/bin";
        assert_eq!(
            merge_path(launchd, shell),
            "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/Users/enzo/.local/bin"
        );
        assert_eq!(merge_path("", "/a:/b:/a"), "/a:/b");
        assert_eq!(merge_path("/a:/b", ""), "/a:/b");
    }
}
