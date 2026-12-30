//! App state on disk, plus read-only loading of transcripts for conversations
//! AgentDeck itself started.
//!
//! - [`Store`]: the user's project list and AgentDeck conversations, persisted as
//!   JSON in `~/Library/Application Support/AgentDeck/state.json`.
//!   `AGENTDECK_STATE` overrides that path. Finished bash runs live in sidecar
//!   files under the same directory, keyed by conversation id.
//! - [`list_conversations`] returns only conversations recorded by AgentDeck.
//!   Claude Code (`~/.claude/projects`) and Codex (`~/.codex/sessions`, SQLite)
//!   history is never imported into the sidebar.
//! - [`load_transcript`] may read a CLI history file for a conversation the app
//!   already owns, so a resumed chat can show its messages. Those files are never
//!   written to.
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

/// How a file differs from where the session started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

/// One file touched during a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChange {
    pub path: String,
    pub kind: ChangeKind,
    /// Lines added / removed; `None` when git has no count (binary file).
    pub adds: Option<u32>,
    pub dels: Option<u32>,
}

/// What a session changed in the code, computed by the app while the session runs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub files: Vec<FileChange>,
    /// One short line on what was done.
    pub recap: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    /// The history file this was read from, when known.
    #[serde(default)]
    pub source: PathBuf,
    /// Files changed during the session; `None` when never computed (older chats, no git).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<SessionSummary>,
    /// Conversation whose agent asked for this one: a subagent's work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Git branch it last worked on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    /// Conversations started inside AgentDeck. CLI history is never copied here.
    #[serde(default)]
    conversations: Vec<ConversationSummary>,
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
    /// Open (or create empty) the default state file.
    ///
    /// `AGENTDECK_STATE` overrides the path so a test instance can avoid the user's store.
    /// Default: `~/Library/Application Support/AgentDeck/state.json`.
    pub fn open_default() -> anyhow::Result<Self> {
        Self::open_at(default_state_path()?)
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
        let path = agentdeck_core::platform::canonicalize(path.as_ref())?;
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
        agentdeck_core::platform::replace_file(&tmp, &self.path)?;
        Ok(())
    }

    /// Conversations AgentDeck recorded for `project_path` (or a folder inside it).
    pub fn conversations_for(&self, project_path: &Path) -> Vec<ConversationSummary> {
        let canon = agentdeck_core::platform::canonicalize(project_path).ok();
        let mut v: Vec<ConversationSummary> = self
            .conversations
            .iter()
            .filter(|c| belongs_to_project(&c.cwd, project_path, canon.as_deref()))
            .cloned()
            .collect();
        v.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms).then_with(|| a.id.cmp(&b.id)));
        v
    }

    /// One pass over the saved AgentDeck conversations, bucketed by project path.
    pub fn conversations_batch(&self, project_paths: &[PathBuf]) -> HashMap<PathBuf, Vec<ConversationSummary>> {
        let targets: Vec<(&PathBuf, Option<PathBuf>)> =
            project_paths.iter().map(|p| (p, agentdeck_core::platform::canonicalize(p).ok())).collect();
        let mut out: HashMap<PathBuf, Vec<ConversationSummary>> =
            project_paths.iter().map(|p| (p.clone(), Vec::new())).collect();
        for conv in &self.conversations {
            for (path, canon) in &targets {
                if belongs_to_project(&conv.cwd, path, canon.as_deref())
                    && let Some(bucket) = out.get_mut(*path)
                {
                    bucket.push(conv.clone());
                }
            }
        }
        for bucket in out.values_mut() {
            bucket.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms).then_with(|| a.id.cmp(&b.id)));
        }
        out
    }

    /// Drop one AgentDeck conversation by id. Saves. Never touches CLI history files.
    pub fn remove_conversation(&mut self, id: &str) -> anyhow::Result<()> {
        if id.is_empty() {
            return Ok(());
        }
        let before = self.conversations.len();
        self.conversations.retain(|c| c.id != id);
        if self.conversations.len() != before {
            self.save()?;
        }
        if !self.path.as_os_str().is_empty() {
            let sidecar = bash_sidecar_path(&self.path, id);
            let _ = std::fs::remove_file(sidecar);
            let _ = std::fs::remove_file(history_path(&self.path, id));
        }
        Ok(())
    }

    /// Record or refresh a conversation started in AgentDeck. Saves.
    pub fn upsert_conversation(&mut self, mut conv: ConversationSummary) -> anyhow::Result<()> {
        if conv.id.is_empty() {
            return Ok(());
        }
        if (conv.source.as_os_str().is_empty() || !conv.source.exists())
            && let Some(src) = locate_source(conv.agent, &conv.id)
        {
            conv.source = src;
        }
        if let Some(existing) = self.conversations.iter_mut().find(|c| c.agent == conv.agent && c.id == conv.id) {
            if !is_placeholder_title(&conv.title) {
                existing.title = conv.title;
            }
            existing.cwd = conv.cwd;
            existing.updated_at_ms = existing.updated_at_ms.max(conv.updated_at_ms);
            if !conv.source.as_os_str().is_empty() {
                existing.source = conv.source;
            }
            if conv.summary.is_some() {
                existing.summary = conv.summary;
            }
            existing.parent = conv.parent.or(existing.parent.take());
            existing.branch = conv.branch.or(existing.branch.take());
        } else {
            if is_placeholder_title(&conv.title) {
                conv.title = UNTITLED.into();
            }
            self.conversations.push(conv);
        }
        self.save()
    }
}

/// Title of a chat until its first message is known. A resumed chat is saved under it before its
/// history is loaded, so it never replaces a real title.
pub const UNTITLED: &str = "Nouvelle conversation";

pub fn is_placeholder_title(title: &str) -> bool {
    let t = title.trim();
    t.is_empty() || t == UNTITLED || t == "New chat" || t == "(untitled)"
}

fn belongs_to_project(cwd: &Path, project_path: &Path, canon: Option<&Path>) -> bool {
    cwd.starts_with(project_path) || canon.is_some_and(|p| cwd.starts_with(p))
}

fn claude_root() -> Option<PathBuf> {
    Some(util::home_dir()?.join(".claude/projects"))
}

fn codex_home() -> Option<PathBuf> {
    Some(util::home_dir()?.join(".codex"))
}

/// Locate a CLI history file for one session id. Read-only; used only to load the
/// transcript of a conversation AgentDeck already recorded.
fn locate_source(agent: AgentKind, id: &str) -> Option<PathBuf> {
    match agent {
        AgentKind::Claude => claude_root().and_then(|r| claude::find_by_id(&r, id)),
        AgentKind::Codex => {
            let home = codex_home()?;
            if let Some(p) = codex::find_by_id(&home.join("sessions"), id) {
                return Some(p);
            }
            if let Some(db) = codex_db::db_if_thread(&home, id) {
                if let Some(p) = codex_db::rollout_path(&db, id).filter(|p| p.is_file()) {
                    return Some(p);
                }
                return Some(db);
            }
            None
        }
        AgentKind::Cursor | AgentKind::Copilot => {
            default_state_path().ok().map(|state| history_path(&state, id)).filter(|p| p.is_file())
        }
    }
}

/// True for a chat that never got a message: the CLI saved nothing under its id, so it
/// cannot be resumed. A titled chat whose file is gone is a lost one, not an unused one.
pub fn is_unused(conv: &ConversationSummary) -> bool {
    is_placeholder_title(&conv.title)
        && !conv.source.is_file()
        && locate_source(conv.agent, &conv.id).is_none()
}

/// Path of AgentDeck's `state.json`. Honors `AGENTDECK_STATE` when set.
pub fn default_state_path() -> anyhow::Result<PathBuf> {
    if let Some(path) = std::env::var_os("AGENTDECK_STATE") {
        return Ok(PathBuf::from(path));
    }
    let dir = agentdeck_core::platform::data_dir().ok_or_else(|| anyhow::anyhow!("HOME is not set"))?;
    Ok(dir.join("state.json"))
}

pub fn state_dir(state_path: &Path) -> PathBuf {
    state_path.parent().unwrap_or(state_path).to_path_buf()
}

fn bash_sidecar_path(state_path: &Path, conv_id: &str) -> PathBuf {
    state_dir(state_path).join("bash").join(format!("{}.json", sanitize_conv_id(conv_id)))
}

/// Where the app keeps the messages of a conversation whose agent has no history it can read.
fn history_path(state_path: &Path, conv_id: &str) -> PathBuf {
    state_dir(state_path).join("history").join(format!("{}.json", sanitize_conv_id(conv_id)))
}

/// Keep the messages of `conv_id`, replacing the ones saved before.
pub fn save_history(state_path: &Path, conv_id: &str, entries: &[TranscriptEntry]) -> anyhow::Result<()> {
    if conv_id.is_empty() {
        return Ok(());
    }
    let path = history_path(state_path, conv_id);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec(entries)?)?;
    agentdeck_core::platform::replace_file(&tmp, &path)?;
    Ok(())
}

fn sanitize_conv_id(id: &str) -> String {
    let cleaned: String = id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    if cleaned.is_empty() { "_".into() } else { cleaned }
}

/// Write finished bash runs for one AgentDeck conversation. Never touches CLI history.
pub fn save_bash_sidecar(state_path: &Path, conv_id: &str, json: &[u8]) -> anyhow::Result<()> {
    if conv_id.is_empty() {
        return Ok(());
    }
    let path = bash_sidecar_path(state_path, conv_id);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut tmp = path.clone().into_os_string();
    tmp.push(".tmp");
    std::fs::write(&tmp, json)?;
    agentdeck_core::platform::replace_file(&tmp, &path)?;
    Ok(())
}

/// Load the bash sidecar for one conversation. Missing file is an empty list.
pub fn load_bash_sidecar(state_path: &Path, conv_id: &str) -> anyhow::Result<Vec<u8>> {
    if conv_id.is_empty() {
        return Ok(b"[]".to_vec());
    }
    let path = bash_sidecar_path(state_path, conv_id);
    match std::fs::read(&path) {
        Ok(bytes) => Ok(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(b"[]".to_vec()),
        Err(e) => Err(e.into()),
    }
}

/// Folders previously discovered from CLI history. AgentDeck no longer imports
/// projects or conversations from Claude Code or Codex, so this is always empty.
pub fn discover_projects() -> Vec<PathBuf> {
    Vec::new()
}

/// AgentDeck conversations whose cwd is `project_path` (or inside it), newest first.
/// CLI-only history is not included.
pub fn list_conversations(project_path: &Path) -> anyhow::Result<Vec<ConversationSummary>> {
    let store = Store::open_default()?;
    Ok(store.conversations_for(project_path))
}

/// Bucket saved AgentDeck conversations by project path (newest first).
pub fn list_conversations_batch(project_paths: &[PathBuf]) -> HashMap<PathBuf, Vec<ConversationSummary>> {
    match Store::open_default() {
        Ok(store) => store.conversations_batch(project_paths),
        Err(_) => project_paths.iter().map(|p| (p.clone(), Vec::new())).collect(),
    }
}

/// The visible messages of one conversation, in order (user / assistant text, tool calls).
pub fn load_transcript(conversation: &ConversationSummary) -> anyhow::Result<Vec<TranscriptEntry>> {
    let resolved;
    let conversation = if conversation.source.as_os_str().is_empty() || !conversation.source.exists() {
        let mut c = conversation.clone();
        if let Some(src) = locate_source(c.agent, &c.id) {
            c.source = src;
        }
        resolved = c;
        &resolved
    } else {
        conversation
    };
    let src = &conversation.source;
    if src.as_os_str().is_empty() || !src.exists() {
        return Ok(Vec::new());
    }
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
        AgentKind::Cursor | AgentKind::Copilot => serde_json::from_slice(&std::fs::read(src)?)?,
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

    fn file_fingerprint(path: &Path) -> (u64, i64) {
        let meta = std::fs::metadata(path).unwrap();
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        (meta.len(), mtime)
    }

    #[test]
    fn cli_history_is_not_listed_and_app_chats_persist() {
        let t = TempDir::new("app-history");
        let proj = t.0.join("proj");
        let wt = proj.join("wt");
        let other = t.0.join("other");
        for d in [&wt, &other] {
            std::fs::create_dir_all(d).unwrap();
        }
        let c = |p: &Path| p.to_str().unwrap().to_string();
        let claude_cli = t.write(
            "claude/-p/cli-only.jsonl",
            &claude_line(&c(&proj), "2026-01-01T00:00:00.000Z", "cli only chat"),
        );
        let claude_wt = t.write(
            "claude/-w/cli-wt.jsonl",
            &claude_line(&c(&wt), "2026-03-01T00:00:00.000Z", "in worktree"),
        );
        let codex = format!(
            "{{\"type\":\"session_meta\",\"timestamp\":\"2026-02-15T00:00:00.000Z\",\"payload\":{{\"id\":\"cx1\",\"cwd\":\"{}\"}}}}\n{{\"timestamp\":\"2026-02-15T00:00:01.000Z\",\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"codex q\"}}]}}}}\n",
            c(&proj)
        );
        let codex_cli = t.write(
            "codex/sessions/2026/02/15/rollout-x-00000000-0000-0000-0000-000000000000.jsonl",
            &codex,
        );
        let before = [
            (claude_cli.clone(), file_fingerprint(&claude_cli)),
            (claude_wt.clone(), file_fingerprint(&claude_wt)),
            (codex_cli.clone(), file_fingerprint(&codex_cli)),
        ];

        // CLI fixtures still parse, proving they would have been importable before.
        assert_eq!(claude::list_all(&t.0.join("claude")).len(), 2);
        assert_eq!(codex::list_all(&t.0.join("codex/sessions")).len(), 1);

        let state = t.0.join("state.json");
        let mut store = Store::open_at(&state).unwrap();
        store.add_project(&proj).unwrap();
        assert!(store.conversations_for(&proj).is_empty());
        assert!(discover_projects().is_empty());

        let app_chat = ConversationSummary {
            agent: AgentKind::Claude,
            id: "app-session-1".into(),
            cwd: proj.clone(),
            title: "started in AgentDeck".into(),
            updated_at_ms: 1_700_000_000_000,
            source: PathBuf::new(),
            summary: None,
            parent: None,
            branch: None,
        };
        store.upsert_conversation(app_chat.clone()).unwrap();
        let listed = store.conversations_for(&proj);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "app-session-1");
        assert_eq!(listed[0].title, "started in AgentDeck");
        assert!(listed.iter().all(|c| c.id != "cli-only" && c.id != "cli-wt" && c.id != "cx1"));

        let batch = store.conversations_batch(&[proj.clone(), other.clone()]);
        assert_eq!(batch.get(&proj).map(Vec::len), Some(1));
        assert_eq!(batch.get(&other).map(Vec::len), Some(0));

        let reopened = Store::open_at(&state).unwrap();
        assert_eq!(reopened.projects().len(), 1);
        let again = reopened.conversations_for(&proj);
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].id, "app-session-1");
        assert_eq!(again[0].title, "started in AgentDeck");

        // Placeholder titles from a fresh resume must not wipe the saved title.
        let mut store = reopened;
        for title in [UNTITLED, "New chat"] {
            store
                .upsert_conversation(ConversationSummary {
                    title: title.into(),
                    updated_at_ms: 1_700_000_000_100,
                    ..app_chat.clone()
                })
                .unwrap();
        }
        assert_eq!(store.conversations_for(&proj)[0].title, "started in AgentDeck");

        for (path, fp) in &before {
            assert_eq!(&file_fingerprint(path), fp, "CLI history file changed: {path:?}");
        }
        assert_eq!(
            std::fs::read_to_string(&claude_cli).unwrap(),
            claude_line(&c(&proj), "2026-01-01T00:00:00.000Z", "cli only chat")
        );
    }

    #[test]
    fn old_state_without_conversations_keeps_projects() {
        let t = TempDir::new("legacy-state");
        let proj = t.0.join("kept");
        std::fs::create_dir_all(&proj).unwrap();
        let state = t.0.join("state.json");
        let json = format!(
            "{{\n  \"projects\": [{{\"id\": \"abc\", \"name\": \"kept\", \"path\": \"{}\"}}]\n}}\n",
            proj.display()
        );
        std::fs::write(&state, json).unwrap();
        let store = Store::open_at(&state).unwrap();
        assert_eq!(store.projects().len(), 1);
        assert_eq!(store.projects()[0].name, "kept");
        assert!(store.conversations_for(&proj).is_empty());
    }

    #[test]
    fn remove_conversation_persists_and_leaves_cli_history() {
        let t = TempDir::new("remove-conv");
        let proj = t.0.join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let claude = t.write("claude/keep.jsonl", "cli\n");
        let state = t.0.join("state.json");
        let mut store = Store::open_at(&state).unwrap();
        store.add_project(&proj).unwrap();
        store
            .upsert_conversation(ConversationSummary {
                agent: AgentKind::Claude,
                id: "keep-me".into(),
                cwd: proj.clone(),
                title: "Keep".into(),
                updated_at_ms: 2,
                source: PathBuf::new(),
                summary: None,
                parent: None,
                branch: None,
            })
            .unwrap();
        store
            .upsert_conversation(ConversationSummary {
                agent: AgentKind::Claude,
                id: "drop-me".into(),
                cwd: proj.clone(),
                title: "Drop".into(),
                updated_at_ms: 1,
                source: PathBuf::new(),
                summary: None,
                parent: None,
                branch: None,
            })
            .unwrap();
        save_bash_sidecar(&state, "drop-me", br#"[{"id":"b1"}]"#).unwrap();
        store.remove_conversation("drop-me").unwrap();
        let listed = store.conversations_for(&proj);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "keep-me");
        let reopened = Store::open_at(&state).unwrap();
        assert_eq!(reopened.conversations_for(&proj).len(), 1);
        assert_eq!(reopened.conversations_for(&proj)[0].id, "keep-me");
        assert!(!state_dir(&state).join("bash/drop-me.json").exists());
        assert_eq!(std::fs::read_to_string(&claude).unwrap(), "cli\n");
    }

    #[test]
    fn only_an_untitled_chat_without_a_file_is_unused() {
        let t = TempDir::new("unused");
        let conv = |title: &str, source: PathBuf| ConversationSummary {
            agent: AgentKind::Claude,
            id: "no-such-session".into(),
            cwd: t.0.clone(),
            title: title.into(),
            updated_at_ms: 1,
            source,
            summary: None,
            parent: None,
            branch: None,
        };
        assert!(is_unused(&conv("New chat", PathBuf::new())));
        assert!(is_unused(&conv("Nouvelle conversation", PathBuf::new())));
        assert!(!is_unused(&conv("Corrige le login", PathBuf::new())), "lost, the user must know");
        assert!(!is_unused(&conv("New chat", t.write("saved.jsonl", "x"))));
    }

    #[test]
    fn session_summary_persists_and_old_state_still_loads() {
        let t = TempDir::new("summary");
        let proj = t.0.join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let state = t.0.join("state.json");
        let mut store = Store::open_at(&state).unwrap();
        let conv = |summary| ConversationSummary {
            agent: AgentKind::Claude,
            id: "c1".into(),
            cwd: proj.clone(),
            title: "Chat".into(),
            updated_at_ms: 1,
            source: PathBuf::new(),
            summary,
            parent: None,
            branch: None,
        };
        store.upsert_conversation(conv(None)).unwrap();
        assert_eq!(store.conversations_for(&proj)[0].summary, None);
        let summary = SessionSummary {
            files: vec![FileChange { path: "a.rs".into(), kind: ChangeKind::Added, adds: Some(3), dels: None }],
            recap: "did it".into(),
        };
        store.upsert_conversation(conv(Some(summary.clone()))).unwrap();
        // A later record without a summary must not erase the stored one.
        store.upsert_conversation(conv(None)).unwrap();
        let reopened = Store::open_at(&state).unwrap();
        assert_eq!(reopened.conversations_for(&proj)[0].summary, Some(summary));

        // State files written before the field existed still deserialize.
        let old = r#"{"projects":[],"conversations":[{"agent":"claude","id":"x","cwd":"/p","title":"t","updated_at_ms":1}]}"#;
        std::fs::write(&state, old).unwrap();
        let loaded = Store::open_at(&state).unwrap();
        assert!(!loaded.recovered_from_corrupt());
    }

    #[test]
    fn bash_sidecar_roundtrip_stays_beside_state() {
        let t = TempDir::new("bash-sidecar");
        let state = t.0.join("AgentDeck/state.json");
        Store::open_at(&state).unwrap();
        let payload = br#"[{"id":"b1","command":"pwd"}]"#;
        save_bash_sidecar(&state, "conv-1", payload).unwrap();
        let loaded = load_bash_sidecar(&state, "conv-1").unwrap();
        assert_eq!(loaded, payload);
        let sidecar = t.0.join("AgentDeck/bash/conv-1.json");
        assert!(sidecar.is_file());
        assert!(!t.0.join(".claude").exists());
        assert!(!t.0.join(".codex").exists());
        assert_eq!(load_bash_sidecar(&state, "missing").unwrap(), b"[]");
    }
}
