//! Codex SQLite history (Codex >= 0.16x): `state_<n>.sqlite` (table `threads`) and
//! `thread_history_<n>.sqlite` (table `thread_items`). Opened strictly read-only.
//! Any failure (missing file/table/column, lock) degrades silently to "no rows"
//! with a single stderr line.

use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::Once;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use crate::util;
#[cfg(test)]
use crate::ConversationSummary;
use crate::TranscriptEntry;
#[cfg(test)]
use agentdeck_core::AgentKind;

#[cfg(test)]
fn warn_once(msg: &str) {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| eprintln!("agentdeck-store: codex sqlite history unavailable: {msg}"));
}

/// Highest `<prefix>_<n>.sqlite` in `dir`.
fn find_db(dir: &Path, prefix: &str) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_string();
            let n: u64 = name.strip_prefix(prefix)?.strip_prefix('_')?.strip_suffix(".sqlite")?.parse().ok()?;
            Some((n, e.path()))
        })
        .max_by_key(|(n, _)| *n)
        .map(|(_, p)| p)
}

fn open_ro(path: &Path) -> rusqlite::Result<Connection> {
    let uri = format!(
        "file:{}?mode=ro",
        path.to_string_lossy().replace('%', "%25").replace('?', "%3f").replace('#', "%23")
    );
    let c = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI,
    )?;
    c.busy_timeout(Duration::from_millis(200))?;
    Ok(c)
}

/// Non-archived, non-subagent threads, one query.
#[cfg(test)]
pub(crate) fn list_all(codex_home: &Path) -> Vec<ConversationSummary> {
    let Some(db) = find_db(codex_home, "state") else { return Vec::new() };
    let run = || -> rusqlite::Result<Vec<ConversationSummary>> {
        let c = open_ro(&db)?;
        let mut st = c.prepare(
            "SELECT id, cwd, title, first_user_message, \
             COALESCE(NULLIF(updated_at_ms, 0), updated_at * 1000) \
             FROM threads WHERE archived = 0 AND source NOT LIKE '%subagent%' AND cwd <> ''",
        )?;
        let rows = st.query_map([], |r| {
            let title: String = r.get(2)?;
            let first: String = r.get(3)?;
            let src = if title.trim().is_empty() { first } else { title };
            Ok(ConversationSummary {
                agent: AgentKind::Codex,
                id: r.get(0)?,
                cwd: PathBuf::from(r.get::<_, String>(1)?),
                title: util::make_title(&src),
                updated_at_ms: r.get::<_, Option<i64>>(4)?.unwrap_or(0),
                source: db.clone(),
                summary: None,
                parent: None,
                branch: None,
            })
        })?;
        rows.collect()
    };
    match run() {
        Ok(v) => v,
        Err(e) => {
            warn_once(&e.to_string());
            Vec::new()
        }
    }
}

/// State database path when `id` is a known thread. Read-only.
pub(crate) fn db_if_thread(codex_home: &Path, id: &str) -> Option<PathBuf> {
    let db = find_db(codex_home, "state")?;
    let c = open_ro(&db).ok()?;
    c.query_row("SELECT 1 FROM threads WHERE id = ?1", [id], |_| Ok(()))
        .ok()
        .map(|_| db)
}

/// Rollout file recorded for a thread, if any.
pub(crate) fn rollout_path(state_db: &Path, id: &str) -> Option<PathBuf> {
    let c = open_ro(state_db).ok()?;
    c.query_row("SELECT rollout_path FROM threads WHERE id = ?1", [id], |r| r.get::<_, String>(0))
        .ok()
        .map(PathBuf::from)
}

fn strip_shell(cmd: &str) -> String {
    // `/bin/zsh -lc "..."` -> inner command
    for pre in ["/bin/zsh -lc ", "/bin/bash -lc ", "zsh -lc ", "bash -lc "] {
        if let Some(rest) = cmd.strip_prefix(pre) {
            let r = rest.trim();
            let r = r
                .strip_prefix('"')
                .and_then(|x| x.strip_suffix('"'))
                .or_else(|| r.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')))
                .unwrap_or(r);
            return r.replace("\\\"", "\"");
        }
    }
    cmd.to_string()
}

fn map_item(v: &Value, out: &mut Vec<TranscriptEntry>) {
    let s = |k: &str| v.get(k).and_then(Value::as_str);
    match s("type") {
        Some("userMessage") => {
            let text: Vec<&str> = v
                .get("content")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|b| b.get("text").and_then(Value::as_str)).collect())
                .unwrap_or_default();
            if let Some(t) = crate::codex::clean_user_text(&text.join("\n")) {
                out.push(TranscriptEntry::User(t));
            }
        }
        Some("agentMessage") => {
            if let Some(t) = s("text").map(str::trim).filter(|t| !t.is_empty()) {
                out.push(TranscriptEntry::Assistant(t.to_string()));
            }
        }
        Some("commandExecution") => out.push(TranscriptEntry::Tool {
            name: "shell".into(),
            summary: util::one_line(&strip_shell(s("command").unwrap_or("")), 160),
        }),
        Some("fileChange") => {
            let first = v.pointer("/changes/0");
            let path = first.and_then(|c| c.get("path")).and_then(Value::as_str).unwrap_or("");
            let kind = first.and_then(|c| c.pointer("/kind/type")).and_then(Value::as_str).unwrap_or("edit");
            let n = v.get("changes").and_then(Value::as_array).map_or(0, Vec::len);
            let extra = if n > 1 { format!(" (+{} more)", n - 1) } else { String::new() };
            out.push(TranscriptEntry::Tool { name: "apply_patch".into(), summary: format!("{kind} {path}{extra}") });
        }
        Some("mcpToolCall") => out.push(TranscriptEntry::Tool {
            name: format!("{}.{}", s("server").unwrap_or("mcp"), s("tool").unwrap_or("tool")),
            summary: String::new(),
        }),
        Some("webSearch") => out.push(TranscriptEntry::Tool {
            name: "web_search".into(),
            summary: util::one_line(s("query").unwrap_or(""), 160),
        }),
        _ => {}
    }
}

/// Transcript of `thread_id` from `thread_history_<n>.sqlite` in `codex_home`.
pub(crate) fn transcript(codex_home: &Path, thread_id: &str) -> anyhow::Result<Vec<TranscriptEntry>> {
    let db = find_db(codex_home, "thread_history")
        .ok_or_else(|| anyhow::anyhow!("no thread_history sqlite in {}", codex_home.display()))?;
    let c = open_ro(&db)?;
    let mut st = c.prepare("SELECT item_json FROM thread_items WHERE thread_id = ?1 ORDER BY rollout_ordinal")?;
    let mut rows = st.query([thread_id])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let json: String = r.get(0)?;
        if let Ok(v) = serde_json::from_str::<Value>(&json) {
            map_item(&v, &mut out);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testutil::TempDir;

    fn make(t: &TempDir) {
        let s = Connection::open(t.0.join("state_7.sqlite")).unwrap();
        s.execute_batch(
            "CREATE TABLE threads (id TEXT, rollout_path TEXT, cwd TEXT, title TEXT, first_user_message TEXT, updated_at INTEGER, updated_at_ms INTEGER, archived INTEGER, source TEXT);
             INSERT INTO threads VALUES ('t1','/nonexistent','/w/p','','  hello   world ',10,0,0,'cli');
             INSERT INTO threads VALUES ('t2','/nonexistent','/w/p','Named','x',10,5000,0,'vscode');
             INSERT INTO threads VALUES ('t3','/nonexistent','/w/p','arch','x',10,5000,1,'cli');
             INSERT INTO threads VALUES ('t4','/nonexistent','/w/p','sub','x',10,5000,0,'{\"subagent\":{}}');",
        )
        .unwrap();
        let h = Connection::open(t.0.join("thread_history_3.sqlite")).unwrap();
        h.execute_batch("CREATE TABLE thread_items (thread_id TEXT, rollout_ordinal INTEGER, item_json TEXT);")
            .unwrap();
        let items = [
            (2, r#"{"type":"agentMessage","text":"Done."}"#),
            (1, r#"{"type":"commandExecution","command":"/bin/zsh -lc \"ls -la\""}"#),
            (0, r##"{"type":"userMessage","content":[{"type":"text","text":"Do it"}]}"##),
            (3, r#"{"type":"fileChange","changes":[{"path":"/a.rs","kind":{"type":"update"}},{"path":"/b.rs","kind":{"type":"add"}}]}"#),
            (4, r#"{"type":"reasoning"}"#),
        ];
        for (o, j) in items {
            h.execute("INSERT INTO thread_items VALUES ('t1', ?1, ?2)", rusqlite::params![o, j]).unwrap();
        }
    }

    #[test]
    fn list_and_transcript() {
        let t = TempDir::new("db");
        make(&t);
        let l = list_all(&t.0);
        let mut got: Vec<_> = l.iter().map(|c| (c.id.as_str(), c.title.as_str(), c.updated_at_ms)).collect();
        got.sort();
        assert_eq!(got, vec![("t1", "hello world", 10_000), ("t2", "Named", 5000)]);
        assert_eq!(rollout_path(&t.0.join("state_7.sqlite"), "t1"), Some(PathBuf::from("/nonexistent")));
        assert_eq!(
            transcript(&t.0, "t1").unwrap(),
            vec![
                TranscriptEntry::User("Do it".into()),
                TranscriptEntry::Tool { name: "shell".into(), summary: "ls -la".into() },
                TranscriptEntry::Assistant("Done.".into()),
                TranscriptEntry::Tool { name: "apply_patch".into(), summary: "update /a.rs (+1 more)".into() },
            ]
        );
    }

    #[test]
    fn missing_or_bad_schema_falls_back() {
        let t = TempDir::new("db-bad");
        assert!(list_all(&t.0).is_empty());
        Connection::open(t.0.join("state_1.sqlite")).unwrap().execute_batch("CREATE TABLE other (x);").unwrap();
        assert!(list_all(&t.0).is_empty());
        assert!(transcript(&t.0, "t1").is_err());
    }
}
