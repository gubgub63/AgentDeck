//! Claude Code history: `<root>/<encoded-cwd>/<session-id>.jsonl`.
//!
//! Records of interest (one JSON object per line):
//! `type: "user"` records (`message.content` = string or blocks; `cwd`, `isSidechain`,
//! `isMeta`) and `type: "assistant"` records (`message.content` = blocks `text`,
//! `tool_use`, `thinking`) are used. Everything else (snapshots, titles, api-request..., attachments) is ignored.
//! Sub-agent transcripts live in nested dirs and are never scanned.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::util;
#[cfg(test)]
use crate::util::Head;
#[cfg(test)]
use crate::ConversationSummary;
use crate::TranscriptEntry;
#[cfg(test)]
use agentdeck_core::AgentKind;

const NOISE_PREFIXES: &[&str] = &[
    "<command-name>",
    "<command-message>",
    "<command-args>",
    "<local-command-",
    "<system-reminder>",
    "<bash-input>",
    "<bash-stdout>",
    "<bash-stderr>",
    "<task-notification",
    "<user-prompt-submit-hook>",
    "<ide_",
    "Caveat:",
    "[Request interrupted",
    "[Image",
    "This session is being continued",
    "Base directory for this skill",
];

pub(crate) fn is_noise(text: &str) -> bool {
    let t = text.trim_start();
    t.is_empty() || NOISE_PREFIXES.iter().any(|p| t.starts_with(p))
}

/// Real user-typed text of a `user` record, or `None` for noise / tool results.
fn user_text(rec: &Value) -> Option<String> {
    if rec.get("isMeta").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    match rec.pointer("/message/content")? {
        Value::String(s) => (!is_noise(s)).then(|| s.trim().to_string()),
        Value::Array(blocks) => {
            let parts: Vec<&str> = blocks
                .iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .filter(|t| !is_noise(t))
                .collect();
            (!parts.is_empty()).then(|| parts.join("\n").trim().to_string())
        }
        _ => None,
    }
}

fn is_sidechain(rec: &Value) -> bool {
    rec.get("isSidechain").and_then(Value::as_bool) == Some(true)
}

#[cfg(test)]
pub(crate) fn scan_file(path: &Path) -> Option<Head> {
    let id = path.file_stem()?.to_str()?.to_string();
    let mut cwd: Option<PathBuf> = None;
    let mut title: Option<String> = None;
    util::scan_head(path, |rec| {
        if is_sidechain(rec) {
            return false;
        }
        if cwd.is_none()
            && let Some(c) = rec.get("cwd").and_then(Value::as_str) {
                cwd = Some(PathBuf::from(c));
            }
        if title.is_none() && rec.get("type").and_then(Value::as_str) == Some("user")
            && let Some(t) = user_text(rec) {
                title = Some(util::make_title(&t));
            }
        cwd.is_some() && title.is_some()
    })
    .ok()?;
    Some(Head {
        id,
        cwd: cwd?,
        title: title.unwrap_or_else(|| "(untitled)".into()),
        updated_at_ms: util::last_timestamp_ms(path),
    })
}

/// History file for one Claude session id, if it still exists. Read-only.
pub(crate) fn find_by_id(root: &Path, id: &str) -> Option<PathBuf> {
    let filename = format!("{id}.jsonl");
    let dirs = std::fs::read_dir(root).ok()?;
    for d in dirs.flatten() {
        let candidate = d.path().join(&filename);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// All Claude conversations under `root` (`~/.claude/projects`).
#[cfg(test)]
pub(crate) fn list_all(root: &Path) -> Vec<ConversationSummary> {
    let mut out = Vec::new();
    let Ok(dirs) = std::fs::read_dir(root) else { return out };
    for d in dirs.flatten() {
        let dp = d.path();
        if !dp.is_dir() {
            continue;
        }
        let Ok(files) = std::fs::read_dir(&dp) else { continue };
        for f in files.flatten() {
            let fp = f.path();
            if fp.extension().and_then(|e| e.to_str()) != Some("jsonl") || !fp.is_file() {
                continue;
            }
            if let Some(h) = util::cached_head(&fp, scan_file) {
                out.push(ConversationSummary {
                    agent: AgentKind::Claude,
                    id: h.id,
                    cwd: h.cwd,
                    title: h.title,
                    updated_at_ms: h.updated_at_ms,
                    source: fp,
                    summary: None,
                    parent: None,
                    branch: None,
                });
            }
        }
    }
    out
}

fn tool_summary(input: &Value) -> String {
    for key in ["command", "file_path", "path", "pattern", "url", "description", "query", "prompt", "skill"] {
        if let Some(s) = input.get(key).and_then(Value::as_str) {
            return util::one_line(s, 160);
        }
    }
    if let Some(q) = input.pointer("/questions/0/question").and_then(Value::as_str) {
        return util::one_line(q, 160);
    }
    String::new()
}

pub(crate) fn transcript(path: &Path) -> std::io::Result<Vec<TranscriptEntry>> {
    let mut out = Vec::new();
    util::scan_all(path, |rec| {
        if is_sidechain(rec) {
            return;
        }
        match rec.get("type").and_then(Value::as_str) {
            Some("user") => {
                if let Some(t) = user_text(rec) {
                    out.push(TranscriptEntry::User(t));
                }
            }
            Some("assistant") => match rec.pointer("/message/content") {
                Some(Value::String(s)) if !s.trim().is_empty() => {
                    out.push(TranscriptEntry::Assistant(s.trim().to_string()));
                }
                Some(Value::Array(blocks)) => {
                    for b in blocks {
                        match b.get("type").and_then(Value::as_str) {
                            Some("text") => {
                                let t = b.get("text").and_then(Value::as_str).unwrap_or("").trim();
                                if !t.is_empty() {
                                    out.push(TranscriptEntry::Assistant(t.to_string()));
                                }
                            }
                            Some("tool_use") => out.push(TranscriptEntry::Tool {
                                name: b.get("name").and_then(Value::as_str).unwrap_or("tool").to_string(),
                                summary: b.get("input").map(tool_summary).unwrap_or_default(),
                            }),
                            _ => {}
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
    })?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testutil::TempDir;

    const FIXTURE: &str = r#"{"type":"file-history-snapshot","snapshot":{}}
{"type":"user","isSidechain":false,"cwd":"/work/proj","sessionId":"abc","timestamp":"2026-01-01T10:00:00.000Z","message":{"role":"user","content":"<command-name>/clear</command-name>"}}
{"type":"user","isSidechain":false,"isMeta":true,"cwd":"/work/proj","timestamp":"2026-01-01T10:00:01.000Z","message":{"role":"user","content":"Caveat: blah"}}
{"type":"user","isSidechain":true,"cwd":"/elsewhere","timestamp":"2026-01-01T10:00:02.000Z","message":{"role":"user","content":"sidechain prompt"}}
{"type":"user","isSidechain":false,"cwd":"/work/proj","timestamp":"2026-01-01T10:00:03.000Z","message":{"role":"user","content":[{"type":"text","text":"<system-reminder>x</system-reminder>"},{"type":"text","text":"  Fix the\n   bug   please "}]}}
{"type":"assistant","isSidechain":false,"timestamp":"2026-01-01T10:00:04.000Z","message":{"role":"assistant","content":[{"type":"thinking","thinking":"hmm"},{"type":"text","text":"Looking."},{"type":"tool_use","name":"Bash","input":{"command":"ls   -la","description":"d"}}]}}
{"type":"user","isSidechain":false,"timestamp":"2026-01-01T10:00:05.000Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t","content":"out"}]}}
{"type":"assistant","isSidechain":true,"timestamp":"2026-01-01T10:00:06.000Z","message":{"role":"assistant","content":[{"type":"text","text":"sub"}]}}
{"type":"assistant","isSidechain":false,"timestamp":"2026-01-01T10:00:07.000Z","message":{"role":"assistant","content":[{"type":"text","text":"Done."}]}}
{"type":"last-prompt"}
"#;

    #[test]
    fn head_and_transcript() {
        let t = TempDir::new("claude");
        let p = t.write("projects/-work-proj/abc.jsonl", FIXTURE);
        let convs = list_all(&t.0.join("projects"));
        assert_eq!(convs.len(), 1);
        let c = &convs[0];
        assert_eq!(c.id, "abc");
        assert_eq!(c.cwd, PathBuf::from("/work/proj"));
        assert_eq!(c.title, "Fix the bug please");
        assert_eq!(c.updated_at_ms, util::parse_rfc3339_ms("2026-01-01T10:00:07.000Z").unwrap());
        assert_eq!(c.source, p);
        let tr = transcript(&p).unwrap();
        assert_eq!(
            tr,
            vec![
                TranscriptEntry::User("Fix the\n   bug   please".into()),
                TranscriptEntry::Assistant("Looking.".into()),
                TranscriptEntry::Tool { name: "Bash".into(), summary: "ls -la".into() },
                TranscriptEntry::Assistant("Done.".into()),
            ]
        );
    }

    #[test]
    fn no_cwd_is_skipped() {
        let t = TempDir::new("claude2");
        t.write("projects/x/a.jsonl", "{\"type\":\"last-prompt\"}\n");
        assert!(list_all(&t.0.join("projects")).is_empty());
    }
}
