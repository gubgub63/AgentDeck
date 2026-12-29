//! Thin, panic-safe wrappers around `agentdeck-store`.
//!
//! The store crate is developed in parallel and may still contain `todo!()` stubs.
//! Every call goes through [`guard`]: a panic or an error becomes "no data" so the UI
//! always runs. Calls are blocking: run them on the background executor.

use crate::i18n::t;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use agentdeck_store::{ConversationSummary, Project, Store, TranscriptEntry};

use crate::session::BashRun;

fn guard<T>(f: impl FnOnce() -> T) -> Option<T> {
    catch_unwind(AssertUnwindSafe(f)).ok()
}

pub fn open_store() -> Option<Store> {
    guard(|| Store::open_default().ok()).flatten()
}

pub fn store_projects(store: &Store) -> Vec<Project> {
    guard(|| store.projects().to_vec()).unwrap_or_default()
}

pub fn store_add(store: &mut Store, path: &Path) -> Option<Project> {
    guard(|| store.add_project(path).ok()).flatten()
}

pub fn store_remove(store: &mut Store, id: &str) {
    let _ = guard(|| store.remove_project(id));
}

pub fn store_upsert_conversation(store: &mut Store, conv: ConversationSummary) {
    let _ = guard(|| store.upsert_conversation(conv));
}

pub fn store_remove_conversation(store: &mut Store, id: &str) {
    let _ = guard(|| store.remove_conversation(id));
}

/// Fallback project when the store cannot persist it (kept in memory only).
pub fn ephemeral_project(path: &Path) -> Project {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    Project { id: path.display().to_string(), name, path: path.to_path_buf() }
}

pub fn conversations_batch(
    store: Option<&Store>,
    paths: &[PathBuf],
) -> std::collections::HashMap<PathBuf, Vec<ConversationSummary>> {
    let Some(store) = store else {
        return paths.iter().map(|p| (p.clone(), Vec::new())).collect();
    };
    guard(|| store.conversations_batch(paths)).unwrap_or_default()
}

pub fn transcript(conv: &ConversationSummary) -> Vec<TranscriptEntry> {
    guard(|| agentdeck_store::load_transcript(conv).ok()).flatten().unwrap_or_default()
}

/// Keep the messages of a conversation whose agent has no history the app can read.
pub fn save_history(conv_id: &str, entries: &[TranscriptEntry]) {
    let Some(path) = state_path() else { return };
    let _ = guard(|| agentdeck_store::save_history(&path, conv_id, entries));
}

fn state_path() -> Option<std::path::PathBuf> {
    agentdeck_store::default_state_path().ok()
}

pub fn load_bash_runs(conv_id: &str) -> Vec<BashRun> {
    let Some(path) = state_path() else { return Vec::new() };
    guard(|| {
        let bytes = agentdeck_store::load_bash_sidecar(&path, conv_id).ok()?;
        serde_json::from_slice(&bytes).ok()
    })
    .flatten()
    .unwrap_or_default()
}

pub fn save_bash_runs(conv_id: &str, runs: &[BashRun]) {
    let Some(path) = state_path() else { return };
    let finished: Vec<&BashRun> = runs.iter().filter(|r| r.status != crate::session::BashStatus::Running).collect();
    let Ok(json) = serde_json::to_vec(&finished) else { return };
    let _ = guard(|| agentdeck_store::save_bash_sidecar(&path, conv_id, &json));
}

/// "3m", "2h", "5d" ... relative to now.
pub fn relative_time(updated_at_ms: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let secs = ((now - updated_at_ms) / 1000).max(0);
    match secs {
        0..=59 => "<1m".into(),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86_399 => format!("{}h", secs / 3600),
        86_400..=2_591_999 => tr!("{}j", "{}d", secs / 86_400),
        _ => tr!("{}mois", "{}mo", secs / 2_592_000),
    }
}

/// "20 min ago", "3 h ago" ... for the line under a reply.
pub fn ago(ms: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let secs = ((now - ms) / 1000).max(0);
    match secs {
        0..=59 => t("à l'instant", "just now").into(),
        60..=3599 => tr!("il y a {} min", "{} min ago", secs / 60),
        3600..=86_399 => tr!("il y a {} h", "{} h ago", secs / 3600),
        86_400..=2_591_999 => tr!("il y a {} j", "{} d ago", secs / 86_400),
        _ => tr!("il y a {} mois", "{} mo ago", secs / 2_592_000),
    }
}

/// What the repository around `dir` is on: its branch, else the short commit. `None` without git.
pub fn checked_out(dir: &std::path::Path) -> Option<String> {
    let root = dir.ancestors().find(|d| d.join(".git").exists())?;
    head_branch(root).or_else(|| {
        let head = std::fs::read_to_string(root.join(".git/HEAD")).ok()?;
        Some(format!("commit {}", head.trim().get(..7)?))
    })
}

/// How a branch is written where room is short: the copy of an Arena candidate goes by its letter.
pub fn short_branch(branch: &str) -> String {
    let letter = branch.strip_prefix("agentdeck/arena-").and_then(|rest| rest.split('-').next());
    match letter {
        Some(letter @ ("a" | "b" | "c")) => format!("Arena {}", letter.to_uppercase()),
        _ => branch.to_string(),
    }
}

/// Branch checked out in `dir`, read from git's own files: cheap enough for the UI thread.
/// `None` without git or on a detached commit.
pub fn head_branch(dir: &std::path::Path) -> Option<String> {
    let dot = dir.join(".git");
    let git = if dot.is_dir() {
        dot
    } else {
        // A worktree: the file says where its own git folder is.
        dir.join(std::fs::read_to_string(&dot).ok()?.trim().strip_prefix("gitdir:")?.trim())
    };
    let head = std::fs::read_to_string(git.join("HEAD")).ok()?;
    head.trim().strip_prefix("ref: refs/heads/").map(str::to_string)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_copy_of_a_candidate_goes_by_its_letter() {
        use super::short_branch;
        assert_eq!(short_branch("agentdeck/arena-b-18f5b1d50b0305982"), "Arena B");
        assert_eq!(short_branch("agentdeck/fix-login"), "agentdeck/fix-login");
        assert_eq!(short_branch("arena-b"), "arena-b");
    }
}
