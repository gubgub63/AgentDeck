//! Thin, panic-safe wrappers around `agentdeck-store`.
//!
//! The store crate is developed in parallel and may still contain `todo!()` stubs.
//! Every call goes through [`guard`]: a panic or an error becomes "no data" so the UI
//! always runs. Calls are blocking: run them on the background executor.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use agentdeck_store::{ConversationSummary, Project, Store, TranscriptEntry};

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

/// Fallback project when the store cannot persist it (kept in memory only).
pub fn ephemeral_project(path: &Path) -> Project {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    Project { id: path.display().to_string(), name, path: path.to_path_buf() }
}

/// Recently used folders from the agents' history, minus throwaway ones
/// (temp dirs, Claude app scratch workspaces) that make poor projects.
pub fn discover() -> Vec<PathBuf> {
    let found = guard(agentdeck_store::discover_projects).unwrap_or_default();
    found.into_iter().filter(|p| !is_throwaway(p)).collect()
}

fn is_throwaway(path: &Path) -> bool {
    let s = path.to_string_lossy();
    ["/tmp/", "/private/tmp/", "/var/folders/", "/private/var/folders/", "/Library/Application Support/Claude/scratch-workspaces/"]
        .iter()
        .any(|prefix| s.starts_with(prefix) || s.contains(prefix))
        || s == "/tmp"
}

pub fn conversations(path: &Path) -> Vec<ConversationSummary> {
    guard(|| agentdeck_store::list_conversations(path).ok()).flatten().unwrap_or_default()
}

pub fn conversations_batch(paths: &[PathBuf]) -> std::collections::HashMap<PathBuf, Vec<ConversationSummary>> {
    guard(|| agentdeck_store::list_conversations_batch(paths)).unwrap_or_default()
}

pub fn transcript(conv: &ConversationSummary) -> Vec<TranscriptEntry> {
    guard(|| agentdeck_store::load_transcript(conv).ok()).flatten().unwrap_or_default()
}

/// "3m", "2h", "5d" ... relative to now.
pub fn relative_time(updated_at_ms: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let secs = ((now - updated_at_ms) / 1000).max(0);
    match secs {
        0..=59 => "now".into(),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86_399 => format!("{}h", secs / 3600),
        86_400..=2_591_999 => format!("{}d", secs / 86_400),
        _ => format!("{}mo", secs / 2_592_000),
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
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86_399 => format!("{} h ago", secs / 3600),
        86_400..=2_591_999 => format!("{} d ago", secs / 86_400),
        _ => format!("{} mo ago", secs / 2_592_000),
    }
}
