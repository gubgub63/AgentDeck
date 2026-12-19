//! App state on disk + read-only import of the agents' own conversation history.
//!
//! - [`Store`]: the user's project list, persisted as JSON in
//!   `~/Library/Application Support/AgentDeck/state.json`.
//! - [`discover_projects`], [`list_conversations`], [`load_transcript`]: read what
//!   Claude Code (`~/.claude/projects`) and Codex (`~/.codex/sessions`) already
//!   recorded. Never written to.
//!
//! This API is the contract the UI codes against.
//!
//! Corrupt state file: [`Store::open_at`] renames it to `state.json.bak`, logs a
//! warning on stderr and starts empty (see [`Store::recovered_from_corrupt`]); it
//! never silently overwrites the bad file.

mod claude;
mod codex;
mod codex_db;
mod util;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use agentdeck_core::AgentKind;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    /// Stable id (derived from the path is fine).
    pub id: String,
    /// Display name, default: last path component.
    pub name: String,
    /// Absolute path of the project folder.
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationSummary {
    pub agent: AgentKind,
    /// What to pass as `SessionConfig::resume`: Claude session id / Codex thread id.
    pub id: String,
    /// Working directory the conversation ran in.
    pub cwd: PathBuf,
    /// First user message, one line, trimmed to ~80 chars. Fallback: "(untitled)".
    pub title: String,
    /// Last activity, Unix milliseconds.
    pub updated_at_ms: i64,
    /// The history file this was read from.
    pub source: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscriptEntry {
    User(String),
    Assistant(String),
    /// A tool call: tool name and a one-line summary (command, file path...).
    Tool { name: String, summary: String },
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Store {
    #[serde(skip)]
    path: PathBuf,
    projects: Vec<Project>,
    #[serde(skip)]
    recovered: bool,
}

/// Stable id from the path (FNV-1a 64, hex).
fn project_id(path: &Path) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in path.to_string_lossy().as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

impl Store {
    /// Open (or create empty) `~/Library/Application Support/AgentDeck/state.json`.
    pub fn open_default() -> anyhow::Result<Self> {
        let home = util::home_dir().ok_or_else(|| anyhow::anyhow!("HOME is not set"))?;
        Self::open_at(home.join("Library/Application Support/AgentDeck/state.json"))
    }

    /// Open (or create empty) the state file at `path`.
    pub fn open_at(path: impl Into<PathBuf>) -> anyhow::Result<Self> {
        let path = path.into();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut store = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<Store>(&bytes) {
                Ok(s) => s,
                Err(e) => {
                    let mut bak = path.clone().into_os_string();
                    bak.push(".bak");
                    std::fs::rename(&path, &bak)?;
                    eprintln!(
                        "agentdeck-store: corrupt state file ({e}); moved to {:?}, starting empty",
                        bak
                    );
                    Store { recovered: true, ..Default::default() }
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Store::default(),
            Err(e) => return Err(e.into()),
        };
        store.path = path;
        Ok(store)
    }

    /// True if the state file was corrupt and has been moved aside to `*.bak`.
    pub fn recovered_from_corrupt(&self) -> bool {
        self.recovered
    }

    pub fn projects(&self) -> &[Project] {
        &self.projects
    }

    /// Add a folder as project (no-op returning the existing one if already there). Saves.
    pub fn add_project(&mut self, path: impl AsRef<Path>) -> anyhow::Result<Project> {
        let path = std::fs::canonicalize(path.as_ref())?;
        if let Some(p) = self.projects.iter().find(|p| p.path == path) {
            return Ok(p.clone());
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        let project = Project { id: project_id(&path), name, path };
        self.projects.push(project.clone());
        self.save()?;
        Ok(project)
    }

    /// Remove by id. Saves.
    pub fn remove_project(&mut self, id: &str) -> anyhow::Result<()> {
        self.projects.retain(|p| p.id != id);
        self.save()
    }

    fn save(&self) -> anyhow::Result<()> {
        let json = serde_json::to_vec_pretty(self)?;
        let mut tmp = self.path.clone().into_os_string();
        tmp.push(".tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

fn claude_root() -> Option<PathBuf> {
    Some(util::home_dir()?.join(".claude/projects"))
}

fn codex_home() -> Option<PathBuf> {
    Some(util::home_dir()?.join(".codex"))
}

fn all_conversations(claude: Option<&Path>, codex_home: Option<&Path>) -> Vec<ConversationSummary> {
    let mut all = Vec::new();
    if let Some(r) = claude {
        all.extend(claude::list_all(r));
    }
    if let Some(h) = codex_home {
        // Rollout files first, then SQLite rows replace same-id entries (DB metadata wins).
        let mut by_id: HashMap<String, ConversationSummary> =
            codex::list_all(&h.join("sessions")).into_iter().map(|c| (c.id.clone(), c)).collect();
        for c in codex_db::list_all(h) {
            by_id.insert(c.id.clone(), c);
        }
        all.extend(by_id.into_values());
    }
    all
}

fn discover_in(claude: Option<&Path>, codex: Option<&Path>) -> Vec<PathBuf> {
    let mut latest: HashMap<PathBuf, i64> = HashMap::new();
    for c in all_conversations(claude, codex) {
        let e = latest.entry(c.cwd).or_insert(i64::MIN);
        *e = (*e).max(c.updated_at_ms);
    }
    let mut v: Vec<(PathBuf, i64)> = latest.into_iter().filter(|(p, _)| p.is_dir()).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v.into_iter().map(|(p, _)| p).collect()
}

fn list_in(
    claude: Option<&Path>,
    codex: Option<&Path>,
    project_path: &Path,
) -> Vec<ConversationSummary> {
    let canon = std::fs::canonicalize(project_path).ok();
    let mut v: Vec<ConversationSummary> = all_conversations(claude, codex)
        .into_iter()
        .filter(|c| {
            c.cwd.starts_with(project_path) || canon.as_ref().is_some_and(|p| c.cwd.starts_with(p))
        })
        .collect();
    v.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms).then_with(|| a.id.cmp(&b.id)));
    v
}

/// Folders that appear as `cwd` in Claude/Codex history, that still exist on disk,
/// most recently used first, without duplicates.
pub fn discover_projects() -> Vec<PathBuf> {
    discover_in(claude_root().as_deref(), codex_home().as_deref())
}

/// Conversations of both agents whose cwd is `project_path` (or inside it, e.g. a
/// worktree under it), newest first.
pub fn list_conversations(project_path: &Path) -> anyhow::Result<Vec<ConversationSummary>> {
    Ok(list_in(claude_root().as_deref(), codex_home().as_deref(), project_path))
}

/// Scan Claude/Codex history ONCE and bucket conversations by project path (newest first).
/// Avoids N full filesystem + SQLite scans when loading N projects at startup.
pub fn list_conversations_batch(project_paths: &[PathBuf]) -> HashMap<PathBuf, Vec<ConversationSummary>> {
    list_batch_in(claude_root().as_deref(), codex_home().as_deref(), project_paths)
}

fn list_batch_in(
    claude: Option<&Path>,
    codex: Option<&Path>,
    project_paths: &[PathBuf],
) -> HashMap<PathBuf, Vec<ConversationSummary>> {
    let all = all_conversations(claude, codex);
    let targets: Vec<(&PathBuf, Option<PathBuf>)> = project_paths
        .iter()
        .map(|p| (p, std::fs::canonicalize(p).ok()))
        .collect();
    let mut out: HashMap<PathBuf, Vec<ConversationSummary>> =
        project_paths.iter().map(|p| (p.clone(), Vec::new())).collect();
    for conv in all {
        for (path, canon) in &targets {
            if conv.cwd.starts_with(path) || canon.as_ref().is_some_and(|cp| conv.cwd.starts_with(cp)) {
                if let Some(bucket) = out.get_mut(*path) {
                    bucket.push(conv.clone());
                }
            }
        }
    }
    for bucket in out.values_mut() {
        bucket.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms).then_with(|| a.id.cmp(&b.id)));
    }
    out
}

/// The visible messages of one conversation, in order (user / assistant text, tool calls).
pub fn load_transcript(conversation: &ConversationSummary) -> anyhow::Result<Vec<TranscriptEntry>> {
    let src = &conversation.source;
    let entries = match conversation.agent {
        AgentKind::Claude => claude::transcript(src)?,
        AgentKind::Codex if src.extension().and_then(|e| e.to_str()) == Some("sqlite") => {
            // Prefer the rollout file if it still exists, else the history database.
            match codex_db::rollout_path(src, &conversation.id).filter(|p| p.is_file()) {
                Some(p) => codex::transcript(&p)?,
                None => codex_db::transcript(src.parent().unwrap_or(Path::new(".")), &conversation.id)?,
            }
        }
        AgentKind::Codex => codex::transcript(src)?,
    };
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use util::testutil::TempDir;

    fn claude_line(cwd: &str, ts: &str, text: &str) -> String {
        format!(
            "{{\"type\":\"user\",\"cwd\":\"{cwd}\",\"timestamp\":\"{ts}\",\"message\":{{\"role\":\"user\",\"content\":\"{text}\"}}}}\n"
        )
    }

    #[test]
    fn store_roundtrip_and_corrupt() {
        let t = TempDir::new("store");
        let proj = t.0.join("myproj");
        std::fs::create_dir_all(&proj).unwrap();
        let state = t.0.join("a/b/state.json");
        let mut s = Store::open_at(&state).unwrap();
        assert!(s.projects().is_empty());
        let p = s.add_project(&proj).unwrap();
        assert_eq!(p.name, "myproj");
        assert_eq!(s.add_project(&proj).unwrap(), p);
        assert_eq!(s.projects().len(), 1);
        let s2 = Store::open_at(&state).unwrap();
        assert_eq!(s2.projects(), std::slice::from_ref(&p));
        let mut s2 = s2;
        s2.remove_project(&p.id).unwrap();
        assert!(Store::open_at(&state).unwrap().projects().is_empty());

        std::fs::write(&state, "{not json").unwrap();
        let s3 = Store::open_at(&state).unwrap();
        assert!(s3.recovered_from_corrupt() && s3.projects().is_empty());
        assert!(state.with_file_name("state.json.bak").exists());
        assert!(Store::open_at(t.0.join("nope/x.json")).is_ok());
        assert!(s2.add_project(t.0.join("missing")).is_err());
    }

    #[test]
    fn list_and_discover() {
        let t = TempDir::new("list");
        let proj = t.0.join("proj");
        let wt = proj.join("wt");
        let other = t.0.join("other");
        let sibling = t.0.join("proj-sibling");
        for d in [&wt, &other, &sibling] {
            std::fs::create_dir_all(d).unwrap();
        }
        let c = |p: &Path| p.to_str().unwrap().to_string();
        t.write("claude/-p/s1.jsonl", &claude_line(&c(&proj), "2026-01-01T00:00:00.000Z", "old one"));
        t.write("claude/-w/s2.jsonl", &claude_line(&c(&wt), "2026-03-01T00:00:00.000Z", "in worktree"));
        t.write("claude/-o/s3.jsonl", &claude_line(&c(&other), "2026-02-01T00:00:00.000Z", "other"));
        t.write("claude/-s/s4.jsonl", &claude_line(&c(&sibling), "2026-02-02T00:00:00.000Z", "sibling"));
        t.write("claude/-g/s5.jsonl", &claude_line("/gone/forever", "2026-04-01T00:00:00.000Z", "gone"));
        let codex = format!(
            "{{\"type\":\"session_meta\",\"timestamp\":\"2026-02-15T00:00:00.000Z\",\"payload\":{{\"id\":\"cx1\",\"cwd\":\"{}\"}}}}\n{{\"timestamp\":\"2026-02-15T00:00:01.000Z\",\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"codex q\"}}]}}}}\n",
            c(&proj)
        );
        t.write("codex/sessions/2026/02/15/rollout-x-00000000-0000-0000-0000-000000000000.jsonl", &codex);
        let (cr, xr) = (t.0.join("claude"), t.0.join("codex"));

        let l = list_in(Some(&cr), Some(&xr), &proj);
        let titles: Vec<_> = l.iter().map(|c| (c.agent, c.title.as_str())).collect();
        assert_eq!(
            titles,
            vec![
                (AgentKind::Claude, "in worktree"),
                (AgentKind::Codex, "codex q"),
                (AgentKind::Claude, "old one"),
            ]
        );
        let d = discover_in(Some(&cr), Some(&xr));
        assert_eq!(d, vec![wt.clone(), proj.clone(), sibling.clone(), other.clone()]);
        assert!(!d.contains(&PathBuf::from("/gone/forever")));
    }
}
