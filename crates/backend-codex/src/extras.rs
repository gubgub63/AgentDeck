//! Usage limits, autocomplete items and `$skill` detection for Codex. Pure functions.
//!
//! Codex over app-server has no slash commands, so no `Command` items are produced.
//! Skills are invoked with `$name`; MCP servers are informational.

use agentdeck_core::{
    AgentKind, CompletionItem, CompletionKind, ImageAttachment, ModelInfo, Severity,
    UsageSnapshot, UsageWindow,
};
use serde_json::{Value, json};

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn window_label(mins: i64) -> String {
    match mins {
        300 => "5h".into(),
        10080 => "7d".into(),
        43200 => "Monthly".into(),
        m if m > 0 && m % 1440 == 0 => format!("{}d", m / 1440),
        m if m > 0 && m % 60 == 0 => format!("{}h", m / 60),
        m => format!("{m}m"),
    }
}

fn severity_for(p: f64) -> Severity {
    if p >= 90.0 {
        Severity::Critical
    } else if p >= 75.0 {
        Severity::Warning
    } else {
        Severity::Normal
    }
}

/// `rateLimits` object (from `account/rateLimits/read` result or the `updated` notification).
pub fn usage_from_rate_limits(rl: &Value, fetched_at_ms: i64) -> Option<UsageSnapshot> {
    let windows: Vec<UsageWindow> = ["primary", "secondary"]
        .iter()
        .filter_map(|k| {
            let w = rl.get(*k).filter(|w| w.is_object())?;
            let pct = w.get("usedPercent").and_then(Value::as_f64)?;
            let mins = w
                .get("windowDurationMins")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            Some(UsageWindow {
                label: window_label(mins),
                used_percent: pct as f32,
                resets_at_ms: w.get("resetsAt").and_then(Value::as_i64).map(|s| s * 1000),
                severity: severity_for(pct),
            })
        })
        .collect();
    if windows.is_empty() {
        return None;
    }
    Some(UsageSnapshot {
        agent: AgentKind::Codex,
        plan: rl.get("planType").and_then(Value::as_str).map(String::from),
        windows,
        fetched_at_ms,
    })
}

/// A skill known from `skills/list`.
#[derive(Debug, Clone, PartialEq)]
pub struct Skill {
    pub name: String,
    pub path: String,
}

fn one_line(s: &str) -> String {
    let line = s
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    if line.chars().count() > 120 {
        let cut: String = line.chars().take(119).collect();
        format!("{}…", cut.trim_end())
    } else {
        line.to_string()
    }
}

/// `skills/list` result -> enabled skills (all `data[]` entries are merged).
pub fn skills_from_list(result: &Value) -> Vec<(Skill, CompletionItem)> {
    let mut out = Vec::new();
    for entry in result
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        for s in entry
            .get("skills")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if s.get("enabled").and_then(Value::as_bool) == Some(false) {
                continue;
            }
            let Some(name) = s
                .get("name")
                .and_then(Value::as_str)
                .filter(|n| !n.is_empty())
            else {
                continue;
            };
            if out
                .iter()
                .any(|(k, _): &(Skill, CompletionItem)| k.name == name)
            {
                continue;
            }
            let desc = s
                .get("shortDescription")
                .and_then(Value::as_str)
                .filter(|d| !d.is_empty())
                .or_else(|| s.get("description").and_then(Value::as_str))
                .unwrap_or_default();
            out.push((
                Skill {
                    name: name.into(),
                    path: s
                        .get("path")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .into(),
                },
                CompletionItem {
                    kind: CompletionKind::Skill,
                    name: name.into(),
                    description: one_line(desc),
                    argument_hint: None,
                    insert: format!("${name} "),
                    status: None,
                },
            ));
        }
    }
    out
}

/// `mcpServerStatus/list` result -> MCP server items. Status: runtime state when known,
/// else the auth state (`notLoggedIn` is shown as `needs-auth`).
pub fn mcp_from_list(result: &Value) -> Vec<CompletionItem> {
    result
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let name = s.get("name").and_then(Value::as_str)?;
            let runtime = s.get("runtimeStatus").and_then(Value::as_str);
            let auth = s.get("authStatus").and_then(Value::as_str);
            let status = match (runtime, auth) {
                (Some("authenticationRequired"), _)
                | (None | Some("notStarted"), Some("notLoggedIn")) => "needs-auth".to_string(),
                (Some(r), _) => r.to_string(),
                // No runtime info: servers with no login flow ("unsupported") or an existing login.
                (None, Some("unsupported" | "oAuth" | "bearerToken")) => "configured".to_string(),
                (None, Some(a)) => a.to_string(),
                (None, None) => "unknown".to_string(),
            };
            Some(CompletionItem {
                kind: CompletionKind::McpServer,
                name: name.into(),
                description: String::new(),
                argument_hint: None,
                insert: String::new(),
                status: Some(status),
            })
        })
        .collect()
}

/// `$name` tokens in `text` that match a known skill, in order, deduplicated.
/// A token starts at `$` preceded by start/whitespace/opening punctuation and
/// continues over `[A-Za-z0-9_:-]`.
pub fn detect_skill_tokens<'a>(text: &str, known: &'a [Skill]) -> Vec<&'a Skill> {
    let mut found: Vec<&Skill> = Vec::new();
    let mut prev: Option<char> = None;
    let chars = text.char_indices();
    for (i, c) in chars {
        if c == '$' && prev.is_none_or(|p| p.is_whitespace() || "([{\"'`,;".contains(p)) {
            let rest = &text[i + 1..];
            let len = rest
                .find(|ch: char| !(ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | ':')))
                .unwrap_or(rest.len());
            let tok = &rest[..len];
            if let Some(s) = known.iter().find(|s| s.name == tok)
                && !found.iter().any(|f| f.name == s.name)
            {
                found.push(s);
            }
        }
        prev = Some(c);
    }
    found
}

/// `model/list` `data[]` -> switcher entries. Hidden models are skipped.
pub fn models_from_list(result: &Value) -> Vec<ModelInfo> {
    let Some(arr) = result.get("data").and_then(Value::as_array) else {
        return vec![];
    };
    arr.iter()
        .filter(|m| m.get("hidden").and_then(Value::as_bool) != Some(true))
        .filter_map(|m| {
            let id = m
                .get("model")
                .or_else(|| m.get("id"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())?;
            let display = m.get("displayName").and_then(Value::as_str).unwrap_or(id);
            let efforts = m
                .get("supportedReasoningEfforts")
                .and_then(Value::as_array)
                .map(|xs| {
                    xs.iter()
                        .filter_map(|e| {
                            e.get("reasoningEffort")
                                .or_else(|| e.get("effort"))
                                .and_then(Value::as_str)
                                .or_else(|| e.as_str())
                                .map(str::to_string)
                        })
                        .collect()
                })
                .unwrap_or_else(|| vec!["low".into(), "medium".into(), "high".into(), "xhigh".into()]);
            Some(ModelInfo {
                id: id.to_string(),
                display_name: display.to_string(),
                is_default: m.get("isDefault").and_then(Value::as_bool).unwrap_or(false),
                efforts,
            })
        })
        .collect()
}

/// `turn/start` input items: the text item unchanged, then one `skill` item per detected token.
pub fn turn_input(text: &str, known: &[Skill]) -> Value {
    let mut items = vec![json!({"type": "text", "text": text})];
    for s in detect_skill_tokens(text, known) {
        items.push(json!({"type": "skill", "name": s.name, "path": s.path}));
    }
    Value::Array(items)
}

/// [`turn_input`] plus one `localImage` item per attached image. An empty text item is
/// dropped when images carry the message.
pub fn turn_input_with_images(text: &str, known: &[Skill], images: &[ImageAttachment]) -> Value {
    let mut items = match turn_input(text, known) {
        Value::Array(items) => items,
        other => vec![other],
    };
    if text.is_empty() && !images.is_empty() {
        items.retain(|i| i["type"] != "text");
    }
    for img in images {
        items.push(json!({"type": "localImage", "path": img.path.to_string_lossy()}));
    }
    Value::Array(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known() -> Vec<Skill> {
        vec![
            Skill {
                name: "impeccable".into(),
                path: "/s/impeccable/SKILL.md".into(),
            },
            Skill {
                name: "plugin:thing".into(),
                path: "/s/thing/SKILL.md".into(),
            },
        ]
    }

    #[test]
    fn models_from_list_reads_catalog() {
        let v = json!({"data":[
            {"id":"o3","model":"o3","displayName":"o3","isDefault":true,"hidden":false,
             "supportedReasoningEfforts":[{"reasoningEffort":"low","description":""},{"reasoningEffort":"high","description":""}]},
            {"id":"hidden","model":"hidden","displayName":"Hidden","isDefault":false,"hidden":true,
             "supportedReasoningEfforts":[]}
        ]});
        let m = models_from_list(&v);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].id, "o3");
        assert_eq!(m[0].efforts, vec!["low", "high"]);
        assert!(m[0].is_default);
    }

    #[test]
    fn usage() {
        let rl = json!({"primary":{"usedPercent":92,"windowDurationMins":300,"resetsAt":1800000000},
            "secondary":{"usedPercent":80.5,"windowDurationMins":10080,"resetsAt":1800500000},"planType":"plus"});
        let s = usage_from_rate_limits(&rl, 1).unwrap();
        assert_eq!(s.plan.as_deref(), Some("plus"));
        assert_eq!(s.windows[0].label, "5h");
        assert_eq!(s.windows[0].severity, Severity::Critical);
        assert_eq!(s.windows[0].resets_at_ms, Some(1800000000000));
        assert_eq!(s.windows[1].label, "7d");
        assert_eq!(s.windows[1].severity, Severity::Warning);
        let free = json!({"primary":{"usedPercent":0,"windowDurationMins":43200,"resetsAt":1},"secondary":null,"planType":"free"});
        let s = usage_from_rate_limits(&free, 1).unwrap();
        assert_eq!(s.windows.len(), 1);
        assert_eq!(s.windows[0].label, "Monthly");
        assert_eq!(s.windows[0].severity, Severity::Normal);
        assert!(usage_from_rate_limits(&json!({"primary":null}), 0).is_none());
        assert_eq!(window_label(120), "2h");
        assert_eq!(window_label(2880), "2d");
        assert_eq!(window_label(7), "7m");
    }

    #[test]
    fn skills_and_mcp() {
        let r = json!({"data":[{"cwd":"/x","skills":[
            {"name":"a","description":"Long\nmore","shortDescription":"Short","path":"/p/a","enabled":true},
            {"name":"b","description":"Desc b","path":"/p/b","enabled":false},
            {"name":"a","description":"dup","path":"/p/a2","enabled":true}]}]});
        let s = skills_from_list(&r);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].1.insert, "$a ");
        assert_eq!(s[0].1.description, "Short");
        assert_eq!(s[0].0.path, "/p/a");
        let m = mcp_from_list(&json!({"data":[
            {"name":"x","authStatus":"oAuth","runtimeStatus":"connected"},
            {"name":"y","authStatus":"notLoggedIn","runtimeStatus":null},
            {"name":"z","authStatus":"bearerToken"}]}));
        let st: Vec<_> = m.iter().map(|i| i.status.clone().unwrap()).collect();
        assert_eq!(st, ["connected", "needs-auth", "configured"]);
    }

    #[test]
    fn fixtures() {
        let rl: Value = serde_json::from_str(include_str!(
            "../../../docs/fixtures/codex-rate-limits-read.json"
        ))
        .unwrap();
        let u = usage_from_rate_limits(&rl["result"]["rateLimits"], 0).unwrap();
        assert_eq!((u.windows.len(), u.plan.as_deref()), (2, Some("plus")));
        let sk: Value = serde_json::from_str(include_str!(
            "../../../docs/fixtures/codex-skills-list.json"
        ))
        .unwrap();
        assert_eq!(skills_from_list(&sk["result"]).len(), 1);
        let m: Value = serde_json::from_str(include_str!(
            "../../../docs/fixtures/codex-mcp-status-list.json"
        ))
        .unwrap();
        assert_eq!(mcp_from_list(&m["result"]).len(), 2);
    }

    #[test]
    fn tokens() {
        let k = known();
        let names = |t: &str| {
            detect_skill_tokens(t, &k)
                .iter()
                .map(|s| s.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(names("use $impeccable now"), ["impeccable"]);
        assert_eq!(names("$impeccable"), ["impeccable"]);
        assert_eq!(
            names("($impeccable), then $plugin:thing."),
            ["impeccable"]
                .map(String::from)
                .into_iter()
                .chain(["plugin:thing".to_string()])
                .collect::<Vec<_>>()
        );
        assert_eq!(names("$impeccable and $impeccable"), ["impeccable"]);
        assert!(names("price$impeccable").is_empty());
        assert!(names("$impeccables").is_empty());
        assert!(names("$unknown $ $$").is_empty());
        assert!(names("no tokens").is_empty());
    }

    #[test]
    fn input_items() {
        let v = turn_input("run $impeccable", &known());
        assert_eq!(v[0], json!({"type":"text","text":"run $impeccable"}));
        assert_eq!(
            v[1],
            json!({"type":"skill","name":"impeccable","path":"/s/impeccable/SKILL.md"})
        );
        assert_eq!(turn_input("plain", &known()).as_array().unwrap().len(), 1);
    }

    #[test]
    fn turn_input_with_images_appends_local_image_items() {
        let images = vec![
            ImageAttachment {
                path: "/tmp/shot.png".into(),
                media_type: "image/png".into(),
            },
            ImageAttachment {
                path: "/tmp/photo.jpg".into(),
                media_type: "image/jpeg".into(),
            },
        ];
        let v = turn_input_with_images("look $impeccable", &known(), &images);
        let items = v.as_array().unwrap();
        assert_eq!(items.len(), 4);
        assert_eq!(items[0], json!({"type":"text","text":"look $impeccable"}));
        assert_eq!(items[1]["type"], "skill");
        assert_eq!(items[2], json!({"type":"localImage","path":"/tmp/shot.png"}));
        assert_eq!(items[3], json!({"type":"localImage","path":"/tmp/photo.jpg"}));

        let only = turn_input_with_images("", &known(), &images[..1]);
        assert_eq!(only, json!([{"type":"localImage","path":"/tmp/shot.png"}]));

        assert_eq!(turn_input_with_images("plain", &known(), &[]), turn_input("plain", &known()));
    }
}
