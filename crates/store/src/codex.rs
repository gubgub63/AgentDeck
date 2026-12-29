//! Codex history: `<root>/YYYY/MM/DD/rollout-*.jsonl` (`~/.codex/sessions`).
//!
//! Two on-disk generations are understood:
//! - current: envelope `{timestamp, type, payload}`; first line `session_meta`
//!   (`payload.id`, `payload.cwd`); conversation items are `response_item` records
//!   whose payload is `message` / `function_call` / `custom_tool_call` /
//!   `local_shell_call`. `event_msg` duplicates are ignored.
//! - legacy (2025): first line `{id, timestamp, instructions}`, then bare items
//!   (`{type: "message", role, content}`); cwd only appears in an
//!   `<environment_context><cwd>` user message.
//!
//! Note: newer Codex builds (0.16x) keep most history in SQLite
//! (`~/.codex/state_5.sqlite` + `thread_history_1.sqlite`), not in these files.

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

/// User messages starting with these are injected context, not typed by the user.
const NOISE_PREFIXES: &[&str] = &[
    "<environment_context>",
    "<user_instructions>",
    "<INSTRUCTIONS>",
    "# AGENTS.md instructions",
    "<skills_instructions>",
    "<permissions",
    "<collaboration_mode>",
    "<user_action>",
    "<turn_aborted>",
    "<subagent_notification>",
    "<system-reminder>",
    "<multi_agent",
];

const IDE_REQUEST_MARKER: &str = "## My request for Codex:";

fn is_noise(text: &str) -> bool {
    let t = text.trim_start();
    t.is_empty() || NOISE_PREFIXES.iter().any(|p| t.starts_with(p))
}

/// The conversation item of a record: payload of `response_item`, or the bare
/// record (legacy). Other envelope types yield an item whose `type` is not an
/// item type, so callers simply don't match them.
fn item(rec: &Value) -> &Value {
    if rec.get("type").and_then(Value::as_str) == Some("response_item") {
        rec.get("payload").unwrap_or(rec)
    } else {
        rec
    }
}

fn message_text(it: &Value) -> String {
    match it.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Typed user text of a user `message` item (None if injected context).
fn user_text(it: &Value) -> Option<String> {
    clean_user_text(&message_text(it))
}

/// Strip IDE wrapper and drop injected context; `None` if nothing typed.
pub(crate) fn clean_user_text(text: &str) -> Option<String> {
    let text = match text.find(IDE_REQUEST_MARKER) {
        Some(i) => &text[i + IDE_REQUEST_MARKER.len()..],
        None => text,
    };
    (!is_noise(text)).then(|| text.trim().to_string())
}

#[cfg(test)]
fn is_msg(it: &Value, role: &str) -> bool {
    it.get("type").and_then(Value::as_str) == Some("message")
        && it.get("role").and_then(Value::as_str) == Some(role)
}

#[cfg(test)]
fn cwd_from_env_context(text: &str) -> Option<PathBuf> {
    let a = text.find("<cwd>")? + 5;
    let b = text[a..].find("</cwd>")? + a;
    Some(PathBuf::from(text[a..b].trim()))
}

#[cfg(test)]
pub(crate) fn scan_file(path: &Path) -> Option<Head> {
    let mut id: Option<String> = None;
    let mut cwd: Option<PathBuf> = None;
    let mut title: Option<String> = None;
    util::scan_head(path, |rec| {
        let ty = rec.get("type").and_then(Value::as_str);
        if ty == Some("session_meta") {
            if let Some(p) = rec.get("payload") {
                id = id.take().or(p.get("id").and_then(Value::as_str).map(String::from));
                cwd = cwd.take().or(p.get("cwd").and_then(Value::as_str).map(PathBuf::from));
            }
        } else if ty == Some("turn_context") && cwd.is_none() {
            cwd = rec.pointer("/payload/cwd").and_then(Value::as_str).map(PathBuf::from);
        } else if ty.is_none() && id.is_none() {
            // legacy first line
            id = rec.get("id").and_then(Value::as_str).map(String::from);
        }
        let it = item(rec);
        if is_msg(it, "user") {
            let raw = message_text(it);
            if cwd.is_none() && raw.contains("<environment_context>") {
                cwd = cwd_from_env_context(&raw);
            }
            if title.is_none()
                && let Some(t) = user_text(it) {
                    title = Some(util::make_title(&t));
                }
        }
        id.is_some() && cwd.is_some() && title.is_some()
    })
    .ok()?;
    let id = id.or_else(|| {
        // rollout-<ts>-<uuid>.jsonl: the uuid is the last 36 chars of the stem
        let stem = path.file_stem()?.to_str()?;
        (stem.len() >= 36).then(|| stem[stem.len() - 36..].to_string())
    })?;
    Some(Head {
        id,
        cwd: cwd?,
        title: title.unwrap_or_else(|| "(untitled)".into()),
        updated_at_ms: util::last_timestamp_ms(path),
    })
}

/// Rollout file for one Codex thread id, if it still exists. Read-only.
pub(crate) fn find_by_id(root: &Path, id: &str) -> Option<PathBuf> {
    let mut files = Vec::new();
    collect_rollouts(root, 0, &mut files);
    files.into_iter().find(|fp| {
        fp.file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|stem| stem.ends_with(id) || stem.contains(id))
    })
}

/// All Codex conversations under `root` (`~/.codex/sessions`), any depth.
#[cfg(test)]
pub(crate) fn list_all(root: &Path) -> Vec<ConversationSummary> {
    let mut files = Vec::new();
    collect_rollouts(root, 0, &mut files);
    files
        .into_iter()
        .filter_map(|fp| {
            let h = util::cached_head(&fp, scan_file)?;
            Some(ConversationSummary {
                agent: AgentKind::Codex,
                id: h.id,
                cwd: h.cwd,
                title: h.title,
                updated_at_ms: h.updated_at_ms,
                source: fp,
                summary: None,
                parent: None,
                branch: None,
            })
        })
        .collect()
}

fn collect_rollouts(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 4 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect_rollouts(&p, depth + 1, out);
        } else if p.extension().and_then(|x| x.to_str()) == Some("jsonl")
            && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("rollout-"))
        {
            out.push(p);
        }
    }
}

/// `["bash","-lc","ls"]` -> `ls`; other arrays joined by spaces.
fn command_to_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Array(a) => {
            let parts: Vec<&str> = a.iter().filter_map(Value::as_str).collect();
            if parts.len() == 3 && parts[1] == "-lc" {
                Some(parts[2].to_string())
            } else if let Some(script) = power_shell_script(&parts) {
                Some(script.to_string())
            } else {
                Some(parts.join(" "))
            }
        }
        _ => None,
    }
}

/// `["pwsh.exe","-NoProfile","-Command","dir"]` -> `dir`.
fn power_shell_script<'a>(parts: &[&'a str]) -> Option<&'a str> {
    let [program, options @ .., flag, script] = parts else { return None };
    let name = program.rsplit(['/', '\\']).next()?.to_ascii_lowercase();
    let known = matches!(name.strip_suffix(".exe").unwrap_or(&name), "powershell" | "pwsh");
    let flag = flag.eq_ignore_ascii_case("-command") || flag.eq_ignore_ascii_case("-c");
    (known && flag && options.iter().all(|o| o.starts_with('-'))).then_some(*script)
}

fn function_call_summary(args: &str) -> String {
    let Ok(v) = serde_json::from_str::<Value>(args) else {
        return util::one_line(args, 160);
    };
    for key in ["command", "cmd", "path", "file_path", "query", "url"] {
        if let Some(s) = v.get(key).and_then(command_to_string) {
            return util::one_line(&s, 160);
        }
    }
    String::new()
}

fn custom_call_summary(name: &str, input: &str) -> String {
    if (name == "apply_patch" || input.trim_start().starts_with("*** Begin Patch"))
        && let Some(l) = input.lines().find(|l| l.starts_with("*** ") && !l.contains("Begin Patch")) {
            return util::one_line(l.trim_start_matches("*** "), 160);
        }
    input
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| util::one_line(l, 160))
        .unwrap_or_default()
}

pub(crate) fn transcript(path: &Path) -> std::io::Result<Vec<TranscriptEntry>> {
    let mut out = Vec::new();
    util::scan_all(path, |rec| {
        let it = item(rec);
        match it.get("type").and_then(Value::as_str) {
            Some("message") => match it.get("role").and_then(Value::as_str) {
                Some("user") => {
                    if let Some(t) = user_text(it) {
                        out.push(TranscriptEntry::User(t));
                    }
                }
                Some("assistant") => {
                    let t = message_text(it);
                    if !t.trim().is_empty() {
                        out.push(TranscriptEntry::Assistant(t.trim().to_string()));
                    }
                }
                _ => {}
            },
            Some("function_call") => out.push(TranscriptEntry::Tool {
                name: it.get("name").and_then(Value::as_str).unwrap_or("tool").to_string(),
                summary: function_call_summary(it.get("arguments").and_then(Value::as_str).unwrap_or("")),
            }),
            Some("custom_tool_call") => {
                let name = it.get("name").and_then(Value::as_str).unwrap_or("tool");
                let input = it.get("input").and_then(Value::as_str).unwrap_or("");
                out.push(TranscriptEntry::Tool {
                    name: name.to_string(),
                    summary: custom_call_summary(name, input),
                });
            }
            Some("local_shell_call") => out.push(TranscriptEntry::Tool {
                name: "shell".into(),
                summary: it
                    .pointer("/action/command")
                    .and_then(command_to_string)
                    .map(|s| util::one_line(&s, 160))
                    .unwrap_or_default(),
            }),
            _ => {}
        }
    })?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testutil::TempDir;

    const NEW: &str = r##"{"timestamp":"2026-02-01T08:00:00.000Z","ordinal":0,"type":"session_meta","payload":{"id":"thread-1","cwd":"/work/proj"}}
{"timestamp":"2026-02-01T08:00:01.000Z","type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"sys"}]}}
{"timestamp":"2026-02-01T08:00:02.000Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"# AGENTS.md instructions\n\n<INSTRUCTIONS>x</INSTRUCTIONS>"}]}}
{"timestamp":"2026-02-01T08:00:03.000Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>\n<cwd>/work/proj</cwd>\n</environment_context>"}]}}
{"timestamp":"2026-02-01T08:00:04.000Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Add a   README\nfile"}]}}
{"timestamp":"2026-02-01T08:00:04.500Z","type":"event_msg","payload":{"type":"item_completed","item":{"type":"UserMessage"}}}
{"timestamp":"2026-02-01T08:00:05.000Z","type":"response_item","payload":{"type":"reasoning","summary":[]}}
{"timestamp":"2026-02-01T08:00:06.000Z","type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{\"command\":[\"bash\",\"-lc\",\"ls -la\"]}","call_id":"c1"}}
{"timestamp":"2026-02-01T08:00:07.000Z","type":"response_item","payload":{"type":"custom_tool_call","name":"apply_patch","input":"*** Begin Patch\n*** Add File: README.md\n+hi\n*** End Patch","call_id":"c2"}}
{"timestamp":"2026-02-01T08:00:08.000Z","type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"c2","output":"ok"}}
{"timestamp":"2026-02-01T08:00:09.000Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Done."}]}}
"##;

    const LEGACY: &str = r##"{"id":"legacy-1","timestamp":"2025-09-16T07:10:06.084Z","instructions":null}
{"record_type":"state"}
{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>\n  <cwd>/old/proj</cwd>\n</environment_context>"}]}
{"type":"message","role":"user","content":[{"type":"input_text","text":"# Context from my IDE setup:\n\n## Active file: a.php\n\n## My request for Codex:\nChange the header"}]}
{"type":"function_call","name":"shell","arguments":"{\"command\":[\"bash\",\"-lc\",\"cat a.php\"]}","call_id":"x"}
{"type":"message","role":"assistant","content":[{"type":"output_text","text":"ok"}]}
"##;

    #[test]
    fn shell_wrappers_of_a_call_are_removed() {
        for (args, to) in [
            (serde_json::json!(["bash", "-lc", "ls"]), "ls"),
            (serde_json::json!([r"C:\Program Files\PowerShell\7\pwsh.exe", "-NoProfile", "-Command", "dir"]), "dir"),
            (serde_json::json!(["powershell", "-c", "dir"]), "dir"),
            (serde_json::json!(["python", "-c", "print(1)"]), "python -c print(1)"),
            (serde_json::json!(["pwsh", "run.ps1", "-c", "x"]), "pwsh run.ps1 -c x"),
        ] {
            assert_eq!(command_to_string(&args).as_deref(), Some(to), "{args}");
        }
    }

    #[test]
    fn new_format() {
        let t = TempDir::new("codex");
        let p = t.write("sessions/2026/02/01/rollout-2026-02-01T08-00-00-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee.jsonl", NEW);
        let convs = list_all(&t.0.join("sessions"));
        assert_eq!(convs.len(), 1);
        let c = &convs[0];
        assert_eq!((c.id.as_str(), c.title.as_str()), ("thread-1", "Add a README file"));
        assert_eq!(c.cwd, PathBuf::from("/work/proj"));
        assert_eq!(c.updated_at_ms, util::parse_rfc3339_ms("2026-02-01T08:00:09.000Z").unwrap());
        assert_eq!(
            transcript(&p).unwrap(),
            vec![
                TranscriptEntry::User("Add a   README\nfile".into()),
                TranscriptEntry::Tool { name: "shell".into(), summary: "ls -la".into() },
                TranscriptEntry::Tool { name: "apply_patch".into(), summary: "Add File: README.md".into() },
                TranscriptEntry::Assistant("Done.".into()),
            ]
        );
    }

    #[test]
    fn legacy_format() {
        let t = TempDir::new("codex-old");
        let p = t.write("sessions/2025/09/16/rollout-2025-09-16T07-10-06-11111111-2222-3333-4444-555555555555.jsonl", LEGACY);
        let c = &list_all(&t.0.join("sessions"))[0];
        assert_eq!((c.id.as_str(), c.title.as_str()), ("legacy-1", "Change the header"));
        assert_eq!(c.cwd, PathBuf::from("/old/proj"));
        assert_eq!(
            transcript(&p).unwrap(),
            vec![
                TranscriptEntry::User("Change the header".into()),
                TranscriptEntry::Tool { name: "shell".into(), summary: "cat a.php".into() },
                TranscriptEntry::Assistant("ok".into()),
            ]
        );
    }
}
