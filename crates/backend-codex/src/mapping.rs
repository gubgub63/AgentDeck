//! Pure mapping from app-server messages to [`AgentEvent`]s. No IO.

use agentdeck_core::{
    AGENTS_SERVER, BROWSER_SERVER,
    ASK_TOOL, AgentEvent, ApprovalDecision, ApprovalRequest, ContextUsage, DEFAULT_CONTEXT_WINDOW,
    TaskItem, TaskState, questions,
};
use serde_json::{Value, json};

/// Item types that are shown as tool calls.
const TOOL_ITEMS: &[&str] = &[
    "commandExecution",
    "fileChange",
    "mcpToolCall",
    "dynamicToolCall",
    "collabAgentToolCall",
    "webSearch",
    "imageView",
    "imageGeneration",
];

fn str_at<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut cur = v;
    for p in path {
        cur = cur.get(*p)?;
    }
    cur.as_str()
}

pub fn turn_id(params: &Value) -> Option<String> {
    str_at(params, &["turn", "id"]).map(str::to_string)
}

/// Map a server notification to zero or more events. Unknown/noisy ones give nothing.
pub fn map_notification(method: &str, params: &Value) -> Vec<AgentEvent> {
    match method {
        "turn/started" => vec![AgentEvent::TurnStarted],
        "item/agentMessage/delta" => match str_at(params, &["delta"]) {
            Some(t) if !t.is_empty() => vec![AgentEvent::TextDelta {
                text: t.to_string(),
            }],
            _ => vec![],
        },
        "item/started" => map_item_started(params.get("item")),
        "item/commandExecution/outputDelta" => match (str_at(params, &["itemId"]), str_at(params, &["delta"])) {
            (Some(id), Some(delta)) if !delta.is_empty() => vec![AgentEvent::ToolOutput {
                id: id.to_string(),
                chunk: delta.to_string(),
            }],
            _ => vec![],
        },
        "item/completed" => map_item_completed(params.get("item")),
        "account/rateLimits/updated" => {
            let mut v = vec![AgentEvent::RateLimit {
                info: params.clone(),
            }];
            if let Some(u) = params
                .get("rateLimits")
                .and_then(|rl| crate::extras::usage_from_rate_limits(rl, crate::extras::now_ms()))
            {
                v.push(AgentEvent::Usage(u));
            }
            v
        }
        "turn/plan/updated" => {
            let steps = params["plan"].as_array().cloned().unwrap_or_default();
            let items = steps
                .iter()
                .map(|s| TaskItem {
                    text: str_at(s, &["step"]).unwrap_or_default().to_string(),
                    state: TaskState::parse(str_at(s, &["status"]).unwrap_or_default()),
                })
                .collect();
            vec![AgentEvent::Tasks { items }]
        }
        "thread/tokenUsage/updated" => context_usage(params).into_iter().collect(),
        "error" => {
            // `willRetry: true` errors are transient (the agent retries); still surface them.
            let msg = str_at(params, &["error", "message"]).unwrap_or("unknown error");
            vec![AgentEvent::Error {
                message: msg.to_string(),
            }]
        }
        "turn/completed" => {
            let failed = str_at(params, &["turn", "status"]) == Some("failed");
            let error = str_at(params, &["turn", "error", "message"]).map(str::to_string);
            vec![AgentEvent::TurnCompleted {
                is_error: failed,
                error,
            }]
        }
        _ => vec![],
    }
}

/// Context fill from `thread/tokenUsage/updated`: the last request's tokens over the
/// model window. `total` is the cumulative session count and is never used.
fn context_usage(params: &Value) -> Option<AgentEvent> {
    let tu = params.get("tokenUsage")?;
    let num = |v: &Value, k: &str| v.get(k).and_then(Value::as_u64);
    let last = tu.get("last")?;
    let used = num(last, "totalTokens").or_else(|| match (num(last, "inputTokens"), num(last, "outputTokens")) {
        (None, None) => None,
        (i, o) => Some(i.unwrap_or(0) + o.unwrap_or(0)),
    })?;
    let window = num(tu, "modelContextWindow")
        .filter(|w| *w > 0)
        .unwrap_or(DEFAULT_CONTEXT_WINDOW);
    Some(AgentEvent::ContextUsage(ContextUsage {
        used_tokens: used,
        context_window: window,
    }))
}

fn map_item_started(item: Option<&Value>) -> Vec<AgentEvent> {
    let Some(item) = item else { return vec![] };
    let (Some(ty), Some(id)) = (str_at(item, &["type"]), str_at(item, &["id"])) else {
        return vec![];
    };
    if !TOOL_ITEMS.contains(&ty) {
        return vec![];
    }
    if ty == "mcpToolCall"
        && let Some(server @ (BROWSER_SERVER | AGENTS_SERVER)) = str_at(item, &["server"])
    {
        let name = format!("{server}.{}", str_at(item, &["tool"]).unwrap_or_default());
        return vec![AgentEvent::ToolCall { id: id.to_string(), name, input: item["arguments"].clone() }];
    }
    vec![AgentEvent::ToolCall {
        id: id.to_string(),
        name: ty.to_string(),
        input: item.clone(),
    }]
}

fn map_item_completed(item: Option<&Value>) -> Vec<AgentEvent> {
    let Some(item) = item else { return vec![] };
    let (Some(ty), Some(id)) = (str_at(item, &["type"]), str_at(item, &["id"])) else {
        return vec![];
    };
    if ty == "agentMessage" {
        // Both "commentary" and "final_answer" phases are visible text.
        return match str_at(item, &["text"]) {
            Some(t) if !t.is_empty() => vec![AgentEvent::AssistantMessage {
                text: t.to_string(),
            }],
            _ => vec![],
        };
    }
    if !TOOL_ITEMS.contains(&ty) {
        return vec![];
    }
    let status = str_at(item, &["status"]).unwrap_or("");
    let is_error =
        matches!(status, "failed" | "declined") || item.get("error").is_some_and(|e| !e.is_null());
    vec![AgentEvent::ToolResult {
        id: id.to_string(),
        output: tool_output(ty, item),
        is_error,
    }]
}

fn tool_output(ty: &str, item: &Value) -> String {
    match ty {
        "commandExecution" => {
            let out = str_at(item, &["aggregatedOutput"]).unwrap_or("");
            if out.is_empty() {
                match item.get("exitCode").and_then(Value::as_i64) {
                    Some(c) => format!("exit code {c}"),
                    None => str_at(item, &["status"]).unwrap_or("").to_string(),
                }
            } else {
                out.to_string()
            }
        }
        "fileChange" => {
            let lines: Vec<String> = item
                .get("changes")
                .and_then(Value::as_array)
                .map(|cs| {
                    cs.iter()
                        .map(|c| {
                            let kind = c.get("kind").map(kind_name).unwrap_or_default();
                            format!("{} {}", kind, str_at(c, &["path"]).unwrap_or("?"))
                        })
                        .collect()
                })
                .unwrap_or_default();
            if lines.is_empty() {
                str_at(item, &["status"]).unwrap_or("").to_string()
            } else {
                lines.join("\n")
            }
        }
        "mcpToolCall" => {
            if let Some(e) = item.get("error").filter(|e| !e.is_null()) {
                return str_at(e, &["message"])
                    .map(str::to_string)
                    .unwrap_or_else(|| e.to_string());
            }
            let result = item.get("result").filter(|r| !r.is_null());
            // A picture is megabytes of base64: its text parts are the output.
            let parts = result.and_then(|r| r["content"].as_array()).map(|parts| {
                let texts = parts.iter().map(|p| str_at(p, &["text"]).unwrap_or("[image]"));
                texts.collect::<Vec<_>>().join("\n")
            });
            parts.or_else(|| result.map(Value::to_string)).unwrap_or_default()
        }
        _ => str_at(item, &["status"]).unwrap_or("").to_string(),
    }
}

fn kind_name(k: &Value) -> String {
    match k {
        Value::String(s) => s.clone(),
        Value::Object(o) => o
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("change")
            .to_string(),
        _ => String::new(),
    }
}

/// Which approval flavour a server request is, to build the right response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalKind {
    Command,
    FileChange,
    Permissions,
    LegacyExec,
    LegacyPatch,
    Question,
    /// Leave to call a tool of an MCP server.
    ToolCall,
}

/// Convert a server request into an approval event, if it is one.
pub fn map_server_request(
    id: &Value,
    method: &str,
    params: &Value,
) -> Option<(ApprovalKind, ApprovalRequest)> {
    let request_id = match id {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let (kind, tool, description) = match method {
        "item/commandExecution/requestApproval" => (
            ApprovalKind::Command,
            "commandExecution",
            str_at(params, &["command"])
                .or(str_at(params, &["reason"]))
                .unwrap_or("command")
                .to_string(),
        ),
        "item/fileChange/requestApproval" => (
            ApprovalKind::FileChange,
            "fileChange",
            str_at(params, &["reason"])
                .or(str_at(params, &["grantRoot"]))
                .unwrap_or("file changes")
                .to_string(),
        ),
        "item/permissions/requestApproval" => (
            ApprovalKind::Permissions,
            "permissions",
            str_at(params, &["reason"])
                .unwrap_or("additional permissions")
                .to_string(),
        ),
        "item/tool/requestUserInput" => (
            ApprovalKind::Question,
            ASK_TOOL,
            questions(params).into_iter().next().map(|q| q.text).unwrap_or_default(),
        ),
        // A form with nothing to fill in is a yes or no. The others need a real form.
        "mcpServer/elicitation/request"
            if params["requestedSchema"]["properties"].as_object().is_some_and(|p| p.is_empty()) =>
        {
            let message = str_at(params, &["message"]).unwrap_or("tool call").to_string();
            (ApprovalKind::ToolCall, str_at(params, &["serverName"]).unwrap_or("mcp"), message)
        }
        "execCommandApproval" => {
            let cmd = params
                .get("command")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .filter(|s| !s.is_empty())
                .or_else(|| str_at(params, &["reason"]).map(str::to_string))
                .unwrap_or_else(|| "command".into());
            (ApprovalKind::LegacyExec, "commandExecution", cmd)
        }
        "applyPatchApproval" => (
            ApprovalKind::LegacyPatch,
            "fileChange",
            str_at(params, &["reason"])
                .unwrap_or("file changes")
                .to_string(),
        ),
        _ => return None,
    };
    Some((
        kind,
        ApprovalRequest {
            request_id,
            tool: tool.into(),
            description,
            input: params.clone(),
        },
    ))
}

/// Build the JSON-RPC `result` for an approval decision.
pub fn approval_result(kind: &ApprovalKind, decision: &ApprovalDecision, params: &Value) -> Value {
    use ApprovalDecision::*;
    match kind {
        ApprovalKind::Question => {
            let given = if let Answer { answers } = decision { answers.as_slice() } else { &[] };
            let answers: serde_json::Map<String, Value> =
                given.iter().map(|(id, a)| (id.clone(), json!({ "answers": a }))).collect();
            json!({ "answers": answers })
        }
        ApprovalKind::ToolCall => match decision {
            Allow => json!({ "action": "accept", "content": {} }),
            AllowForSession => json!({ "action": "accept", "content": {}, "_meta": { "persist": "session" } }),
            Deny { .. } | Answer { .. } => json!({ "action": "decline" }),
        },
        ApprovalKind::Command | ApprovalKind::FileChange => {
            let d = match decision {
                Allow => "accept",
                AllowForSession => "acceptForSession",
                Deny { .. } | Answer { .. } => "decline",
            };
            json!({ "decision": d })
        }
        ApprovalKind::LegacyExec | ApprovalKind::LegacyPatch => {
            let d = match decision {
                Allow => "approved",
                AllowForSession => "approved_for_session",
                Deny { .. } | Answer { .. } => "denied",
            };
            json!({ "decision": d })
        }
        ApprovalKind::Permissions => match decision {
            Allow | AllowForSession => json!({
                "permissions": params.get("permissions").cloned().unwrap_or_else(|| json!({})),
                "scope": if matches!(decision, AllowForSession) { "session" } else { "turn" },
            }),
            Deny { .. } | Answer { .. } => json!({ "permissions": {}, "scope": "turn" }),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions_and_plans_are_mapped() {
        let params = json!({"questions": [{"id": "q1", "header": "Lieu", "question": "Où ?", "options": [{"label": "Ici", "description": ""}]}]});
        let (kind, req) = map_server_request(&json!(7), "item/tool/requestUserInput", &params).unwrap();
        assert_eq!((req.tool.as_str(), req.description.as_str()), (ASK_TOOL, "Où ?"));
        let answer = ApprovalDecision::Answer { answers: vec![("q1".into(), vec!["Ici".into()])] };
        assert_eq!(approval_result(&kind, &answer, &params), json!({"answers": {"q1": {"answers": ["Ici"]}}}));
        assert_eq!(approval_result(&kind, &ApprovalDecision::Deny { message: None }, &params), json!({"answers": {}}));
        let evs = map_notification("turn/plan/updated", &json!({"plan": [{"step": "Lire", "status": "inProgress"}]}));
        assert!(matches!(&evs[..], [AgentEvent::Tasks { items }] if items[0].state == TaskState::Active));
    }

    fn lines(name: &str) -> Vec<crate::rpc::Incoming> {
        let path = format!("{}/../../docs/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{path}: {e}"))
            .lines()
            .filter_map(crate::rpc::parse_line)
            .collect()
    }

    fn events(name: &str) -> (Vec<AgentEvent>, Vec<(ApprovalKind, ApprovalRequest)>) {
        let mut evs = vec![];
        let mut apps = vec![];
        for m in lines(name) {
            match m {
                crate::rpc::Incoming::Notification { method, params } => {
                    evs.extend(map_notification(&method, &params))
                }
                crate::rpc::Incoming::ServerRequest { id, method, params } => {
                    if let Some(a) = map_server_request(&id, &method, &params) {
                        apps.push(a)
                    }
                }
                _ => {}
            }
        }
        (evs, apps)
    }

    #[test]
    fn text_turn_fixture() {
        let (evs, apps) = events("codex-text-turn.jsonl");
        assert!(apps.is_empty());
        assert!(matches!(evs.first(), Some(AgentEvent::TurnStarted)));
        let text: String = evs
            .iter()
            .filter_map(|e| {
                if let AgentEvent::TextDelta { text } = e {
                    Some(text.as_str())
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(text.trim(), "pong");
        assert!(
            evs.iter().any(
                |e| matches!(e, AgentEvent::AssistantMessage { text } if text.trim() == "pong")
            )
        );
        assert!(
            evs.iter()
                .any(|e| matches!(e, AgentEvent::RateLimit { .. }))
        );
        assert!(matches!(
            evs.last(),
            Some(AgentEvent::TurnCompleted {
                is_error: false,
                error: None
            })
        ));
    }

    #[test]
    fn approval_turn_fixture() {
        let (evs, apps) = events("codex-approval-turn.jsonl");
        assert!(!apps.is_empty(), "expected an approval request");
        let (_, req) = &apps[0];
        assert!(req.tool == "commandExecution" || req.tool == "fileChange");
        assert!(!req.description.is_empty());
        assert!(evs.iter().any(|e| matches!(e, AgentEvent::ToolCall { .. })));
        assert!(
            evs.iter()
                .any(|e| matches!(e, AgentEvent::ToolResult { .. }))
        );
        assert!(matches!(evs.last(), Some(AgentEvent::TurnCompleted { .. })));
    }

    #[test]
    fn approval_responses() {
        let p = json!({"permissions": {"network": {"enabled": true}}});
        assert_eq!(
            approval_result(&ApprovalKind::Command, &ApprovalDecision::Allow, &p),
            json!({"decision": "accept"})
        );
        assert_eq!(
            approval_result(
                &ApprovalKind::FileChange,
                &ApprovalDecision::AllowForSession,
                &p
            ),
            json!({"decision": "acceptForSession"})
        );
        assert_eq!(
            approval_result(
                &ApprovalKind::Command,
                &ApprovalDecision::Deny { message: None },
                &p
            ),
            json!({"decision": "decline"})
        );
        assert_eq!(
            approval_result(&ApprovalKind::LegacyExec, &ApprovalDecision::Allow, &p),
            json!({"decision": "approved"})
        );
        let ask = json!({"serverName": "agentdeck_browser", "message": "Allow click?", "requestedSchema": {"type": "object", "properties": {}}});
        let (kind, request) = map_server_request(&json!(7), "mcpServer/elicitation/request", &ask).unwrap();
        assert_eq!((request.tool.as_str(), request.description.as_str()), ("agentdeck_browser", "Allow click?"));
        assert_eq!(approval_result(&kind, &ApprovalDecision::Allow, &ask)["action"], "accept");
        assert_eq!(approval_result(&kind, &ApprovalDecision::Deny { message: None }, &ask)["action"], "decline");
        let form = json!({"message": "Who?", "requestedSchema": {"type": "object", "properties": {"name": {"type": "string"}}}});
        assert!(map_server_request(&json!(8), "mcpServer/elicitation/request", &form).is_none());
        let allow = approval_result(&ApprovalKind::Permissions, &ApprovalDecision::Allow, &p);
        assert_eq!(allow["permissions"], p["permissions"]);
        assert_eq!(allow["scope"], "turn");
    }

    #[test]
    fn errors_and_failures() {
        let e = map_notification(
            "error",
            &json!({"error": {"message": "nope"}, "willRetry": false}),
        );
        assert!(matches!(&e[0], AgentEvent::Error { message } if message == "nope"));
        let t = map_notification(
            "turn/completed",
            &json!({"turn": {"status": "failed", "error": {"message": "bad"}}}),
        );
        assert!(
            matches!(&t[0], AgentEvent::TurnCompleted { is_error: true, error: Some(m) } if m == "bad")
        );
    }

    #[test]
    fn noise_and_garbage_are_ignored() {
        assert!(map_notification("mcpServer/startupStatus/updated", &json!({})).is_empty());
        assert!(map_notification("item/completed", &json!(null)).is_empty());
        assert!(map_notification("item/started", &json!({"item": 3})).is_empty());
        assert!(map_server_request(&json!(1), "weird/request", &json!({})).is_none());
    }

    #[test]
    fn command_output_delta_maps_to_tool_output() {
        let ev = map_notification(
            "item/commandExecution/outputDelta",
            &json!({"itemId": "c1", "delta": "LIVE2\n"}),
        );
        assert!(matches!(
            &ev[..],
            [AgentEvent::ToolOutput { id, chunk }] if id == "c1" && chunk == "LIVE2\n"
        ));
        assert!(
            map_notification(
                "item/commandExecution/outputDelta",
                &json!({"itemId": "c1", "delta": ""}),
            )
            .is_empty()
        );
    }

    #[test]
    fn tool_result_error_status() {
        let ev = map_notification(
            "item/completed",
            &json!({"item": {"type": "commandExecution", "id": "c1", "status": "declined", "aggregatedOutput": ""}}),
        );
        assert!(matches!(
            &ev[0],
            AgentEvent::ToolResult { is_error: true, .. }
        ));
    }

    #[test]
    fn maps_thread_token_usage_updated_to_context_usage() {
        let (evs, _) = events("codex-text-turn.jsonl");
        let ctx = evs
            .iter()
            .find_map(|e| match e {
                AgentEvent::ContextUsage(c) => Some(*c),
                _ => None,
            })
            .expect("context usage event");
        assert_eq!(ctx.used_tokens, 21289);
        assert_eq!(ctx.context_window, 258_400);

        // fallbacks: input + output, then total; default window
        let evs = map_notification(
            "thread/tokenUsage/updated",
            &json!({"tokenUsage": {"last": {"inputTokens": 100, "outputTokens": 20}}}),
        );
        assert!(matches!(
            evs.as_slice(),
            [AgentEvent::ContextUsage(ContextUsage { used_tokens: 120, context_window: 200_000 })]
        ));
        // Cumulative `total` is session billing, not the current window.
        let evs = map_notification(
            "thread/tokenUsage/updated",
            &json!({"tokenUsage": {"total": {"totalTokens": 7}, "modelContextWindow": 1000}}),
        );
        assert!(evs.is_empty());
        let (approval, _) = events("codex-approval-turn.jsonl");
        let last = approval
            .iter()
            .rev()
            .find_map(|e| match e {
                AgentEvent::ContextUsage(c) => Some(*c),
                _ => None,
            })
            .expect("context usage event");
        assert_eq!(last.used_tokens, 20_677);
        assert_ne!(last.used_tokens, 41_313);
        assert!(map_notification("thread/tokenUsage/updated", &json!({})).is_empty());
    }
}
