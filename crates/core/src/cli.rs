//! Which agent CLIs are installed, and Single-CLI-first Arena slot defaults.
//!
//! Arena never requires both Claude Code and Codex. With one CLI installed, both
//! slots default to that CLI. Codex is an optional choice when it is on `PATH`.

use std::path::{Path, PathBuf};

use crate::AgentKind;

/// Binary name of the official CLI (`claude`, `codex`...).
pub fn binary_name(kind: AgentKind) -> &'static str {
    match kind {
        AgentKind::Claude => "claude",
        AgentKind::Codex => "codex",
        AgentKind::Cursor => "cursor-agent",
        AgentKind::Copilot => "copilot",
    }
}

/// True when the CLI binary is on `PATH` or at an explicit override path.
pub fn cli_installed(kind: AgentKind) -> bool {
    resolve_cli(kind).is_some()
}

/// Installed CLIs, Claude first.
pub fn installed_clis() -> Vec<AgentKind> {
    AgentKind::ALL.into_iter().filter(|k| cli_installed(*k)).collect()
}

/// Resolve the CLI path: env override (`AGENTDECK_CLAUDE_BIN`, `AGENTDECK_CODEX_BIN`...), then `PATH`.
pub fn resolve_cli(kind: AgentKind) -> Option<PathBuf> {
    let env_key = match kind {
        AgentKind::Claude => "AGENTDECK_CLAUDE_BIN",
        AgentKind::Codex => "AGENTDECK_CODEX_BIN",
        AgentKind::Cursor => "AGENTDECK_CURSOR_BIN",
        AgentKind::Copilot => "AGENTDECK_COPILOT_BIN",
    };
    if let Some(p) = std::env::var_os(env_key) {
        let path = PathBuf::from(p);
        if path.is_file() {
            return Some(path);
        }
    }
    find_on_path(binary_name(kind))
}

/// Where `name` is on `PATH`. On Windows, `name` may leave out `.exe` or `.cmd`.
pub fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let names: Vec<String> = if cfg!(windows) && Path::new(name).extension().is_none() {
        // What npm and the installers write; the rest of `PATHEXT` is scripts of the system.
        ["exe", "cmd", "bat", "com"].iter().map(|e| format!("{name}.{e}")).collect()
    } else {
        vec![name.to_string()]
    };
    for dir in std::env::split_paths(&path) {
        for name in &names {
            let candidate = dir.join(name);
            if is_executable(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata().map(|m| m.permissions().mode() & 0o111 != 0).unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// One Arena slot: backend + optional model. The task is the same for all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArenaSlot {
    pub kind: AgentKind,
    pub model: Option<String>,
}

/// Default: two parallel sessions of the active CLI (or the only installed CLI).
///
/// Codex is never required. If `active` is missing or not installed, the first
/// installed CLI is used. If nothing is installed, both slots still name Claude
/// so the UI can render; start will fail later with a visible error.
pub fn default_arena_slots(active: Option<AgentKind>, installed: &[AgentKind]) -> [ArenaSlot; 2] {
    let slots = default_arena_slots_n(2, active, installed);
    [slots[0].clone(), slots[1].clone()]
}

/// `count` parallel sessions of the active CLI. Count is clamped to `2..=3` for a
/// live Arena; tests may pass other values to assert start-time validation.
pub fn default_arena_slots_n(count: usize, active: Option<AgentKind>, installed: &[AgentKind]) -> Vec<ArenaSlot> {
    let kind = pick_active(active, installed);
    (0..count.max(1)).map(|_| ArenaSlot { kind, model: None }).collect()
}

/// Backends the user may pick for a slot: every installed CLI, or both names when
/// detection found none (so a mis-detected PATH still lets the user try).
pub fn selectable_backends(installed: &[AgentKind]) -> Vec<AgentKind> {
    if installed.is_empty() {
        vec![AgentKind::Claude, AgentKind::Codex]
    } else {
        installed.to_vec()
    }
}

fn pick_active(active: Option<AgentKind>, installed: &[AgentKind]) -> AgentKind {
    if let Some(kind) = active
        && (installed.is_empty() || installed.contains(&kind))
    {
        return kind;
    }
    installed.first().copied().unwrap_or(AgentKind::Claude)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_cli_defaults_both_slots_to_that_cli() {
        let slots = default_arena_slots(Some(AgentKind::Claude), &[AgentKind::Claude]);
        assert_eq!(slots[0].kind, AgentKind::Claude);
        assert_eq!(slots[1].kind, AgentKind::Claude);

        let slots = default_arena_slots(Some(AgentKind::Codex), &[AgentKind::Codex]);
        assert_eq!(slots[0].kind, AgentKind::Codex);
        assert_eq!(slots[1].kind, AgentKind::Codex);
    }

    #[test]
    fn active_cli_wins_when_both_are_installed() {
        let both = [AgentKind::Claude, AgentKind::Codex];
        let slots = default_arena_slots(Some(AgentKind::Codex), &both);
        assert_eq!(slots[0].kind, AgentKind::Codex);
        assert_eq!(slots[1].kind, AgentKind::Codex);
        assert_eq!(selectable_backends(&both), both);
    }

    #[test]
    fn inactive_missing_cli_falls_back_to_installed() {
        let slots = default_arena_slots(Some(AgentKind::Codex), &[AgentKind::Claude]);
        assert_eq!(slots[0].kind, AgentKind::Claude);
        assert_eq!(selectable_backends(&[AgentKind::Claude]), vec![AgentKind::Claude]);
    }

    #[test]
    fn three_slot_defaults_stay_on_the_active_cli() {
        let slots = default_arena_slots_n(3, Some(AgentKind::Claude), &[AgentKind::Claude, AgentKind::Codex]);
        assert_eq!(slots.len(), 3);
        assert!(slots.iter().all(|s| s.kind == AgentKind::Claude));
    }
}
