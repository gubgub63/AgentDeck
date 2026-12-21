//! Autocomplete items from Claude's `initialize` and `mcp_status` control responses.
//!
//! Rules:
//! - `commands` entries with a name starting with `__` are internal and hidden.
//! - `mcp__<server>__<prompt>` -> McpPrompt (insert `/mcp__server__prompt `).
//! - `builtin: true` -> Command.
//! - `source` "user"/"synced" (custom commands/skills from ~/.claude) or a plugin-qualified
//!   name (`plugin:skill`) -> Skill. Anything else -> Command.
//!   All of them are invoked by sending `/name ` as a normal user message.
//! - `agents` -> Agent, insert `Use the <name> agent to ` (`@agent` is not available with `-p`).
//! - `mcp_status.mcpServers` -> McpServer (informational, empty insert, status as reported).

use agentdeck_core::{CompletionItem, CompletionKind, ModelInfo};
use serde_json::Value;

const MAX_DESC: usize = 120;

pub fn one_line(s: &str) -> String {
    let line = s
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    if line.chars().count() > MAX_DESC {
        let cut: String = line.chars().take(MAX_DESC - 1).collect();
        format!("{}…", cut.trim_end())
    } else {
        line.to_string()
    }
}

fn non_empty(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

/// `initialize.models[]` -> switcher entries. Empty when the CLI reports none.
pub fn models_from_initialize(resp: &Value) -> Vec<ModelInfo> {
    let Some(arr) = resp.get("models").and_then(Value::as_array) else {
        return vec![];
    };
    arr.iter()
        .filter_map(|m| {
            let id = m
                .get("value")
                .or_else(|| m.get("id"))
                .or_else(|| m.get("model"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())?;
            let display = m
                .get("displayName")
                .or_else(|| m.get("display_name"))
                .or_else(|| m.get("name"))
                .and_then(Value::as_str)
                .unwrap_or(id);
            Some(ModelInfo {
                id: id.to_string(),
                display_name: display.to_string(),
                is_default: m.get("isDefault").and_then(Value::as_bool).unwrap_or(false),
                efforts: vec!["low".into(), "medium".into(), "high".into(), "max".into()],
            })
        })
        .collect()
}

/// `initialize` response (`response.response`) -> commands, skills, MCP prompts, agents.
pub fn from_initialize(resp: &Value) -> Vec<CompletionItem> {
    let mut out = Vec::new();
    for c in resp
        .get("commands")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(name) = non_empty(c, "name") else {
            continue;
        };
        if name.starts_with("__") {
            continue;
        }
        let builtin = c.get("builtin").and_then(Value::as_bool).unwrap_or(false);
        let source = c.get("source").and_then(Value::as_str);
        let kind = if name.starts_with("mcp__") {
            CompletionKind::McpPrompt
        } else if builtin {
            CompletionKind::Command
        } else if matches!(source, Some("user" | "synced")) || name.contains(':') {
            CompletionKind::Skill
        } else {
            CompletionKind::Command
        };
        let desc = non_empty(c, "menuDescription")
            .or_else(|| non_empty(c, "description"))
            .unwrap_or_default();
        out.push(CompletionItem {
            kind,
            insert: format!("/{name} "),
            description: one_line(&desc),
            argument_hint: non_empty(c, "argumentHint"),
            status: None,
            name,
        });
    }
    for a in resp
        .get("agents")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(name) = non_empty(a, "name") else {
            continue;
        };
        out.push(CompletionItem {
            kind: CompletionKind::Agent,
            insert: format!("Use the {name} agent to "),
            description: one_line(&non_empty(a, "description").unwrap_or_default()),
            argument_hint: None,
            status: None,
            name,
        });
    }
    out
}

/// `mcp_status` response (`response.response`) -> MCP servers.
pub fn from_mcp_status(resp: &Value) -> Vec<CompletionItem> {
    resp.get("mcpServers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let name = non_empty(s, "name")?;
            Some(CompletionItem {
                kind: CompletionKind::McpServer,
                description: non_empty(s, "transport").unwrap_or_default(),
                argument_hint: None,
                insert: String::new(),
                status: non_empty(s, "status"),
                name,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn models_from_initialize_reads_catalog() {
        let r = json!({"models":[{"value":"opus","displayName":"Opus"},{"id":"sonnet","name":"Sonnet"}]});
        let m = models_from_initialize(&r);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].id, "opus");
        assert_eq!(m[1].display_name, "Sonnet");
        assert!(models_from_initialize(&json!({})).is_empty());
    }

    #[test]
    fn initialize_items() {
        let r = json!({
            "commands":[
                {"name":"compact","description":"Clear history","argumentHint":"[instructions]","menuDescription":"Clear history but keep a summary","builtin":true,"source":null,"aliases":[]},
                {"name":"__internal","description":"x","builtin":true},
                {"name":"my-skill","description":"Does things\nsecond line","source":"user"},
                {"name":"plugin:thing","description":"P"},
                {"name":"mcp__srv__prompt","description":"M"},
                {"name":"review","description":"R","argumentHint":""}
            ],
            "agents":[{"name":"Explore","description":"Search"}]
        });
        let items = from_initialize(&r);
        let by = |n: &str| items.iter().find(|i| i.name == n).unwrap();
        assert_eq!(items.len(), 6);
        assert_eq!(by("compact").kind, CompletionKind::Command);
        assert_eq!(by("compact").insert, "/compact ");
        assert_eq!(
            by("compact").description,
            "Clear history but keep a summary"
        );
        assert_eq!(
            by("compact").argument_hint.as_deref(),
            Some("[instructions]")
        );
        assert_eq!(by("my-skill").kind, CompletionKind::Skill);
        assert_eq!(by("my-skill").description, "Does things");
        assert_eq!(by("plugin:thing").kind, CompletionKind::Skill);
        assert_eq!(by("mcp__srv__prompt").kind, CompletionKind::McpPrompt);
        assert_eq!(by("review").kind, CompletionKind::Command);
        assert!(by("review").argument_hint.is_none());
        assert_eq!(by("Explore").kind, CompletionKind::Agent);
        assert_eq!(by("Explore").insert, "Use the Explore agent to ");
    }

    #[test]
    fn fixture() {
        let lines: Vec<Value> =
            include_str!("../../../docs/fixtures/claude-control-responses.jsonl")
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect();
        let init = from_initialize(&lines[0]["response"]["response"]);
        assert_eq!(init.len(), 6);
        assert_eq!(
            init.iter()
                .filter(|i| i.kind == CompletionKind::Skill)
                .count(),
            2
        );
        let mcp = from_mcp_status(&lines[1]["response"]["response"]);
        assert_eq!(mcp.len(), 2);
    }

    #[test]
    fn mcp_items_and_truncation() {
        let r =
            json!({"mcpServers":[{"name":"context7","status":"needs-auth","transport":"http"}]});
        let i = from_mcp_status(&r);
        assert_eq!(i[0].kind, CompletionKind::McpServer);
        assert_eq!(i[0].status.as_deref(), Some("needs-auth"));
        assert_eq!(i[0].insert, "");
        assert!(one_line(&"x".repeat(300)).chars().count() <= MAX_DESC);
        assert!(from_initialize(&json!({})).is_empty());
    }
}
