//! Pure mapping from Claude `stream-json` stdout lines to [`AgentEvent`]s,
//! and builders for the JSON lines we write to stdin.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use agentdeck_core::{AgentEvent, ApprovalDecision, ApprovalRequest, CompletionItem};

use crate::{completions, usage};
use serde_json::{Value, json};

/// What we remember about a pending `can_use_tool` request so the reply can echo it.
#[derive(Debug, Clone)]
pub struct Pending {
    pub input: Value,
    pub suggestions: Option<Value>,
}

pub type PendingMap = Arc<Mutex<HashMap<String, Pending>>>;

/// Request ids of the control requests sent at session start (answers are routed by id).
pub const INIT_REQUEST_ID: &str = "agentdeck-init";
pub const MCP_REQUEST_ID: &str = "agentdeck-mcp";

/// Stateful line mapper (state: session announced once, pending approvals).
#[derive(Debug)]
pub struct Mapper {
    started: bool,
    pending: PendingMap,
    /// Autocomplete items from `initialize` / `mcp_status`, re-sent in full on each answer.
    init_items: Vec<CompletionItem>,
    mcp_items: Vec<CompletionItem>,
}

impl Mapper {
    pub fn new(pending: PendingMap) -> Self {
        Self {
            started: false,
            pending,
            init_items: vec![],
            mcp_items: vec![],
        }
    }

    pub fn map_line(&mut self, line: &str) -> Vec<AgentEvent> {
        let line = line.trim();
        if line.is_empty() {
            return vec![];
        }
        match serde_json::from_str::<Value>(line) {
            Ok(v) => self.map_value(&v),
            Err(e) => vec![AgentEvent::Error {
                message: format!("malformed line from claude: {e}"),
            }],
        }
    }

    pub fn map_value(&mut self, v: &Value) -> Vec<AgentEvent> {
        let mut out = Vec::new();
        match v.get("type").and_then(Value::as_str) {
            Some("system") => {
                // Claude Code 2.x announces the session on the first system line
                // (`hook_started`, `init`, …) before any user message. Waiting only
                // for `subtype: init` left a new chat stuck in Starting.
                if !self.started
                    && let Some(id) = v.get("session_id").and_then(Value::as_str)
                    && !id.is_empty()
                {
                    self.started = true;
                    out.push(AgentEvent::SessionStarted {
                        session_id: id.to_string(),
                        model: v.get("model").and_then(Value::as_str).map(String::from),
                    });
                }
            }
            Some("stream_event") => {
                // Subagent output (non-null parent_tool_use_id) is dropped: the parent's
                // ToolCall/ToolResult already represent it.
                if !v.get("parent_tool_use_id").is_none_or(Value::is_null) {
                    return out;
                }
                let ev = &v["event"];
                if ev["type"] == "content_block_delta"
                    && ev["delta"]["type"] == "text_delta"
                    && let Some(t) = ev["delta"]["text"].as_str()
                    && !t.is_empty()
                {
                    out.push(AgentEvent::TextDelta {
                        text: t.to_string(),
                    });
                }
            }
            Some("assistant") => {
                if !v.get("parent_tool_use_id").is_none_or(Value::is_null) {
                    return out;
                }
                if let Some(blocks) = v["message"]["content"].as_array() {
                    let text: String = blocks
                        .iter()
                        .filter(|b| b["type"] == "text")
                        .filter_map(|b| b["text"].as_str())
                        .collect();
                    if !text.is_empty() {
                        out.push(AgentEvent::AssistantMessage { text });
                    }
                    for b in blocks.iter().filter(|b| b["type"] == "tool_use") {
                        out.push(AgentEvent::ToolCall {
                            id: b["id"].as_str().unwrap_or_default().to_string(),
                            name: b["name"].as_str().unwrap_or_default().to_string(),
                            input: b["input"].clone(),
                        });
                    }
                }
            }
            Some("user") => {
                if let Some(blocks) = v["message"]["content"].as_array() {
                    for b in blocks.iter().filter(|b| b["type"] == "tool_result") {
                        out.push(AgentEvent::ToolResult {
                            id: b["tool_use_id"].as_str().unwrap_or_default().to_string(),
                            output: flatten_content(&b["content"]),
                            is_error: b["is_error"].as_bool().unwrap_or(false),
                        });
                    }
                }
            }
            Some("control_request") => {
                let req = &v["request"];
                if req["subtype"] == "can_use_tool" {
                    let request_id = v["request_id"].as_str().unwrap_or_default().to_string();
                    let tool = req["tool_name"].as_str().unwrap_or_default().to_string();
                    let input = req["input"].clone();
                    let description = req["description"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .unwrap_or_else(|| summarize_input(&tool, &input));
                    let suggestions = req
                        .get("permission_suggestions")
                        .filter(|s| !s.is_null())
                        .cloned();
                    self.pending.lock().unwrap().insert(
                        request_id.clone(),
                        Pending {
                            input: input.clone(),
                            suggestions,
                        },
                    );
                    out.push(AgentEvent::ApprovalRequested(ApprovalRequest {
                        request_id,
                        tool,
                        description,
                        input,
                    }));
                }
            }
            Some("rate_limit_event") => {
                out.push(AgentEvent::RateLimit {
                    info: v["rate_limit_info"].clone(),
                });
                if let Some(u) = usage::from_rate_limit_info(&v["rate_limit_info"], usage::now_ms())
                {
                    out.push(AgentEvent::Usage(u));
                }
            }
            Some("result") => {
                let is_error = v["is_error"].as_bool().unwrap_or(false)
                    || v["subtype"].as_str().is_some_and(|s| s != "success");
                let error = if is_error {
                    v["result"]
                        .as_str()
                        .map(String::from)
                        .or_else(|| v["subtype"].as_str().map(String::from))
                } else {
                    None
                };
                out.push(AgentEvent::TurnCompleted { is_error, error });
            }
            Some("control_response") => {
                let resp = &v["response"];
                let id = resp["request_id"].as_str().unwrap_or_default();
                let body = &resp["response"];
                if resp["subtype"] == "success" && (id == INIT_REQUEST_ID || id == MCP_REQUEST_ID) {
                    if id == INIT_REQUEST_ID {
                        self.init_items = completions::from_initialize(body);
                        let models = completions::models_from_initialize(body);
                        if !models.is_empty() {
                            out.push(AgentEvent::AvailableModels { models });
                        }
                    } else {
                        self.mcp_items = completions::from_mcp_status(body);
                    }
                    let mut items = self.init_items.clone();
                    items.extend(self.mcp_items.iter().cloned());
                    out.push(AgentEvent::Completions { items });
                } else if resp["subtype"] == "success"
                    && id.starts_with("agentdeck-model")
                    && let Some(model) = body.get("model").and_then(Value::as_str)
                {
                    out.push(AgentEvent::ModelChanged {
                        model: model.to_string(),
                        effort: body.get("effort").and_then(Value::as_str).map(str::to_string),
                    });
                }
            }
            // ack of our interrupt, keep_alive, unknown: ignored.
            _ => {}
        }
        out
    }
}

fn flatten_content(c: &Value) -> String {
    match c {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|i| match i {
                Value::String(s) => Some(s.as_str()),
                _ => i["text"].as_str(),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn summarize_input(tool: &str, input: &Value) -> String {
    for key in [
        "command",
        "file_path",
        "path",
        "url",
        "pattern",
        "description",
    ] {
        if let Some(s) = input[key].as_str() {
            return format!("{tool}: {s}");
        }
    }
    format!("{tool}: {input}")
}

// ---- stdin line builders -------------------------------------------------

pub fn user_message_line(text: &str) -> String {
    json!({"type":"user","message":{"role":"user","content":text}}).to_string()
}

pub fn control_request_line(request_id: &str, subtype: &str) -> String {
    json!({"type":"control_request","request_id":request_id,"request":{"subtype":subtype}})
        .to_string()
}

/// Control request with extra fields (`model`, `mode`, `max_thinking_tokens`, …).
pub fn control_request_with(request_id: &str, request: Value) -> String {
    json!({"type":"control_request","request_id":request_id,"request":request}).to_string()
}

pub fn interrupt_line(request_id: &str) -> String {
    json!({"type":"control_request","request_id":request_id,"request":{"subtype":"interrupt"}})
        .to_string()
}

pub fn approval_line(
    request_id: &str,
    decision: &ApprovalDecision,
    pending: Option<&Pending>,
) -> String {
    let response = match decision {
        ApprovalDecision::Allow | ApprovalDecision::AllowForSession => {
            let mut r = json!({
                "behavior": "allow",
                "updatedInput": pending.map(|p| p.input.clone()).unwrap_or_else(|| json!({})),
            });
            if matches!(decision, ApprovalDecision::AllowForSession)
                && let Some(s) = pending.and_then(|p| p.suggestions.clone())
            {
                r["updatedPermissions"] = s;
            }
            r
        }
        ApprovalDecision::Deny { message } => json!({
            "behavior": "deny",
            "message": message.clone().unwrap_or_else(|| "Denied by user".into()),
        }),
    };
    json!({"type":"control_response","response":{"subtype":"success","request_id":request_id,"response":response}})
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(fixture: &str) -> (Vec<AgentEvent>, PendingMap) {
        let pending: PendingMap = Default::default();
        let mut m = Mapper::new(pending.clone());
        let evs = fixture.lines().flat_map(|l| m.map_line(l)).collect();
        (evs, pending)
    }

    #[test]
    fn text_turn() {
        let (evs, _) = run(include_str!(
            "../../../docs/fixtures/claude-text-turn.jsonl"
        ));
        assert!(matches!(
            &evs[0],
            AgentEvent::SessionStarted { model: Some(_), .. }
        ));
        assert_eq!(
            evs.iter()
                .filter(|e| matches!(e, AgentEvent::SessionStarted { .. }))
                .count(),
            1
        );
        let deltas: String = evs
            .iter()
            .filter_map(|e| {
                if let AgentEvent::TextDelta { text } = e {
                    Some(text.as_str())
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(deltas, "pong");
        assert!(
            evs.iter()
                .any(|e| matches!(e, AgentEvent::AssistantMessage { text } if text == "pong"))
        );
        assert!(
            evs.iter()
                .any(|e| matches!(e, AgentEvent::RateLimit { .. }))
        );
        assert!(matches!(
            evs.last().unwrap(),
            AgentEvent::TurnCompleted {
                is_error: false,
                error: None
            }
        ));
    }

    #[test]
    fn approval_turn() {
        let (evs, pending) = run(include_str!(
            "../../../docs/fixtures/claude-approval-turn.jsonl"
        ));
        let req = evs
            .iter()
            .find_map(|e| {
                if let AgentEvent::ApprovalRequested(r) = e {
                    Some(r)
                } else {
                    None
                }
            })
            .expect("approval request");
        assert_eq!(req.tool, "Write");
        assert!(!req.description.is_empty());
        assert!(pending.lock().unwrap().contains_key(&req.request_id));
        assert!(
            evs.iter()
                .any(|e| matches!(e, AgentEvent::ToolCall { name, .. } if name == "Write"))
        );
        assert!(
            evs.iter()
                .any(|e| matches!(e, AgentEvent::ToolResult { .. }))
        );
        assert!(matches!(
            evs.last().unwrap(),
            AgentEvent::TurnCompleted { .. }
        ));
    }

    #[test]
    fn robust_to_garbage() {
        let mut m = Mapper::new(Default::default());
        assert!(matches!(
            m.map_line("not json")[0],
            AgentEvent::Error { .. }
        ));
        assert!(m.map_line("{\"type\":\"whatever\"}").is_empty());
        assert!(m.map_line("{}").is_empty());
        assert!(m.map_line("[1,2]").is_empty());
        assert!(m.map_line("").is_empty());
    }

    #[test]
    fn subagent_deltas_ignored() {
        let mut m = Mapper::new(Default::default());
        let l = r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"x"}},"parent_tool_use_id":"toolu_1"}"#;
        assert!(m.map_line(l).is_empty());
    }

    #[test]
    fn system_hook_started_marks_session_ready() {
        let mut m = Mapper::new(Default::default());
        let line = r#"{"type":"system","subtype":"hook_started","hook_name":"SessionStart:startup","session_id":"40a83f4e-7c85-452e-bd27-d6aa00000000"}"#;
        let evs = m.map_line(line);
        assert!(matches!(
            &evs[0],
            AgentEvent::SessionStarted { session_id, .. } if session_id.starts_with("40a83f4e")
        ));
        let again = m.map_line(
            r#"{"type":"system","subtype":"init","session_id":"40a83f4e-7c85-452e-bd27-d6aa00000000","model":"opus"}"#,
        );
        assert!(again.is_empty());
    }

    #[test]
    fn control_responses_become_completions() {
        let mut m = Mapper::new(Default::default());
        let init = r#"{"type":"control_response","response":{"subtype":"success","request_id":"agentdeck-init","response":{"commands":[{"name":"usage","description":"Show usage","builtin":true}],"agents":[]}}}"#;
        let mcp = r#"{"type":"control_response","response":{"subtype":"success","request_id":"agentdeck-mcp","response":{"mcpServers":[{"name":"s","status":"connected"}]}}}"#;
        let a = m.map_line(init);
        assert!(matches!(&a[0], AgentEvent::Completions { items } if items.len() == 1));
        let b = m.map_line(mcp);
        assert!(matches!(&b[0], AgentEvent::Completions { items } if items.len() == 2));
        assert!(
            !a.iter()
                .chain(&b)
                .any(|e| matches!(e, AgentEvent::SessionStarted { .. }))
        );
        // unrelated control responses (interrupt ack) stay silent
        let ack = r#"{"type":"control_response","response":{"subtype":"success","request_id":"zzz","response":{}}}"#;
        assert!(m.map_line(ack).is_empty());
    }

    #[test]
    fn rate_limit_event_also_emits_usage() {
        let (evs, _) = run(include_str!(
            "../../../docs/fixtures/claude-text-turn.jsonl"
        ));
        assert!(evs.iter().any(|e| matches!(e, AgentEvent::Usage(_))));
    }

    #[test]
    fn approval_lines() {
        let p = Pending {
            input: json!({"a":1}),
            suggestions: Some(json!([{"type":"addRules"}])),
        };
        let v: Value =
            serde_json::from_str(&approval_line("r1", &ApprovalDecision::Allow, Some(&p))).unwrap();
        assert_eq!(v["response"]["request_id"], "r1");
        assert_eq!(v["response"]["response"]["behavior"], "allow");
        assert_eq!(v["response"]["response"]["updatedInput"]["a"], 1);
        assert!(
            v["response"]["response"]
                .get("updatedPermissions")
                .is_none()
        );
        let v: Value = serde_json::from_str(&approval_line(
            "r1",
            &ApprovalDecision::AllowForSession,
            Some(&p),
        ))
        .unwrap();
        assert_eq!(
            v["response"]["response"]["updatedPermissions"][0]["type"],
            "addRules"
        );
        let v: Value = serde_json::from_str(&approval_line(
            "r1",
            &ApprovalDecision::Deny {
                message: Some("no".into()),
            },
            None,
        ))
        .unwrap();
        assert_eq!(v["response"]["response"]["behavior"], "deny");
        assert_eq!(v["response"]["response"]["message"], "no");
    }
}
