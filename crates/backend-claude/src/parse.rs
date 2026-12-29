//! Pure mapping from Claude `stream-json` stdout lines to [`AgentEvent`]s,
//! and builders for the JSON lines we write to stdin.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use agentdeck_core::{
    ASK_TOOL, AgentEvent, ApprovalDecision, ApprovalRequest, CompletionItem, ContextUsage,
    DEFAULT_CONTEXT_WINDOW, PLAN_TOOL, TaskItem, TaskState, questions,
};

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
    /// Model context window, updated from `result.modelUsage.*.contextWindow`.
    context_window: u64,
    /// Prompt tokens of the latest parent assistant / message_start usage.
    /// `result.usage` is cumulative across tool steps and must not replace this.
    last_prompt_tokens: Option<u64>,
    /// Claude background task id → spawning tool_use id (or the task id itself).
    task_ids: HashMap<String, String>,
    /// Subagent ids that outlive the parent `tool_result` until `task_notification`.
    backgrounded: HashSet<String>,
    /// The agent's task list, by task id.
    tasks: Vec<(String, TaskItem)>,
    /// `TaskCreate` calls whose result will give the task id: tool_use id → subject.
    creating: HashMap<String, String>,
}

impl Mapper {
    pub fn new(pending: PendingMap) -> Self {
        Self {
            started: false,
            pending,
            init_items: vec![],
            mcp_items: vec![],
            context_window: DEFAULT_CONTEXT_WINDOW,
            last_prompt_tokens: None,
            task_ids: HashMap::new(),
            backgrounded: HashSet::new(),
            tasks: vec![],
            creating: HashMap::new(),
        }
    }

    fn tasks_event(&self) -> AgentEvent {
        AgentEvent::Tasks { items: self.tasks.iter().map(|(_, t)| t.clone()).collect() }
    }

    /// Calls that only keep the agent's task list. `None` for any other tool.
    fn task_tool(&mut self, id: &str, name: &str, input: &Value) -> Option<Vec<AgentEvent>> {
        let text = |k: &str| input[k].as_str().unwrap_or_default().to_string();
        match name {
            "TodoWrite" => {
                let todos = input["todos"].as_array().cloned().unwrap_or_default();
                self.tasks = todos
                    .iter()
                    .map(|t| {
                        let item = TaskItem {
                            text: t["content"].as_str().unwrap_or_default().to_string(),
                            state: TaskState::parse(t["status"].as_str().unwrap_or_default()),
                        };
                        (String::new(), item)
                    })
                    .collect();
            }
            "TaskCreate" => {
                self.creating.insert(id.to_string(), text("subject"));
                return Some(vec![]);
            }
            "TaskUpdate" => {
                let task = text("taskId");
                if input["status"] == "deleted" {
                    self.tasks.retain(|(t, _)| *t != task);
                } else if let Some((_, item)) = self.tasks.iter_mut().find(|(t, _)| *t == task) {
                    if let Some(status) = input["status"].as_str() {
                        item.state = TaskState::parse(status);
                    }
                    if let Some(subject) = input["subject"].as_str() {
                        item.text = subject.to_string();
                    }
                }
            }
            "TaskList" | "TaskGet" => return Some(vec![]),
            _ => return None,
        }
        Some(vec![self.tasks_event()])
    }

    /// The result of a `TaskCreate` names the new task: "Task #3 created successfully: ...".
    fn task_created(&mut self, tool_use: &str, output: &str, is_error: bool) -> Option<AgentEvent> {
        let subject = self.creating.remove(tool_use)?;
        let id: String = output.split_once('#')?.1.chars().take_while(|c| c.is_alphanumeric()).collect();
        if is_error || id.is_empty() {
            return None;
        }
        // A new list starts once the previous one is done.
        if self.tasks.iter().all(|(_, t)| t.state == TaskState::Done) {
            self.tasks.clear();
        }
        self.tasks.push((id, TaskItem { text: subject, state: TaskState::Pending }));
        Some(self.tasks_event())
    }

    pub fn map_line(&mut self, line: &str) -> Vec<AgentEvent> {
        let line = line.trim();
        if line.is_empty() || is_cli_notice(line) {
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
                self.map_system_task(v, &mut out);
            }
            Some("stream_event") => {
                // Nested subagent stream: keep the parent transcript clean, but mark
                // the spawning Agent/Task as still running.
                if let Some(parent) = parent_tool_use_id(v) {
                    out.push(AgentEvent::SubagentProgress { id: parent });
                    return out;
                }
                let ev = &v["event"];
                if ev["type"] == "message_start"
                    && let Some(used) = prompt_tokens(&ev["message"]["usage"])
                {
                    self.last_prompt_tokens = Some(used);
                    out.push(self.context_usage(used));
                }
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
                let parent = parent_tool_use_id(v);
                if parent.is_none()
                    && let Some(used) = prompt_tokens(&v["message"]["usage"])
                {
                    self.last_prompt_tokens = Some(used);
                    out.push(self.context_usage(used));
                }
                if let Some(blocks) = v["message"]["content"].as_array() {
                    if parent.is_none() {
                        let text: String = blocks
                            .iter()
                            .filter(|b| b["type"] == "text")
                            .filter_map(|b| b["text"].as_str())
                            .collect();
                        if !text.is_empty() {
                            out.push(AgentEvent::AssistantMessage { text });
                        }
                    } else if let Some(id) = parent.clone() {
                        out.push(AgentEvent::SubagentProgress { id });
                    }
                    for b in blocks.iter().filter(|b| b["type"] == "tool_use") {
                        let id = b["id"].as_str().unwrap_or_default().to_string();
                        let name = b["name"].as_str().unwrap_or_default().to_string();
                        let input = b["input"].clone();
                        if parent.is_none()
                            && let Some(events) = self.task_tool(&id, &name, &input)
                        {
                            out.extend(events);
                            continue;
                        }
                        if parent.is_none() {
                            out.push(AgentEvent::ToolCall {
                                id: id.clone(),
                                name: name.clone(),
                                input: input.clone(),
                            });
                        }
                        if is_subagent_tool(&name) {
                            let (label, subagent_type) = subagent_meta(&input);
                            let backgrounded = input.get("run_in_background").and_then(Value::as_bool).unwrap_or(false);
                            if backgrounded {
                                self.backgrounded.insert(id.clone());
                            }
                            out.push(AgentEvent::SubagentStarted {
                                id,
                                label,
                                subagent_type,
                                parent_id: parent.clone(),
                                backgrounded,
                            });
                        }
                    }
                }
            }
            Some("user") => {
                if let Some(parent) = parent_tool_use_id(v) {
                    out.push(AgentEvent::SubagentProgress { id: parent });
                }
                if let Some(blocks) = v["message"]["content"].as_array() {
                    for b in blocks.iter().filter(|b| b["type"] == "tool_result") {
                        let id = b["tool_use_id"].as_str().unwrap_or_default().to_string();
                        let is_error = b["is_error"].as_bool().unwrap_or(false);
                        if let Some(event) = self.task_created(&id, &flatten_content(&b["content"]), is_error) {
                            out.push(event);
                        }
                        out.push(AgentEvent::ToolResult {
                            id: id.clone(),
                            output: flatten_content(&b["content"]),
                            is_error,
                        });
                        // Background Agent/Task calls return immediately; the subagent
                        // stays live until `task_notification` / `task_updated`.
                        if !self.backgrounded.contains(&id) {
                            out.push(AgentEvent::SubagentFinished { id, failed: is_error });
                        }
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
                        .filter(|s| !s.is_empty() && !matches!(tool.as_str(), ASK_TOOL | PLAN_TOOL))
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
                if let Some(window) = v["modelUsage"].as_object().and_then(|m| {
                    m.values()
                        .filter_map(|u| u["contextWindow"].as_u64())
                        .find(|w| *w > 0)
                }) {
                    self.context_window = window;
                }
                // Prefer the latest assistant request. `result.usage` is the billed
                // sum across every API call in the turn and overstates the window.
                let used = self.last_prompt_tokens.or_else(|| {
                    v["usage"]["iterations"]
                        .as_array()
                        .and_then(|it| it.last())
                        .and_then(prompt_tokens)
                });
                if let Some(used) = used {
                    out.push(self.context_usage(used));
                }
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

impl Mapper {
    fn context_usage(&self, used_tokens: u64) -> AgentEvent {
        AgentEvent::ContextUsage(ContextUsage {
            used_tokens,
            context_window: self.context_window,
        })
    }

    fn map_system_task(&mut self, v: &Value, out: &mut Vec<AgentEvent>) {
        match v.get("subtype").and_then(Value::as_str) {
            Some("task_started") => self.on_task_started(v, out),
            Some("task_progress") => {
                if let Some(id) = self.task_subagent_id(v) {
                    out.push(AgentEvent::SubagentProgress { id });
                }
            }
            Some("task_updated") => {
                if v["patch"]["is_backgrounded"].as_bool() == Some(true)
                    && let Some(id) = self.task_subagent_id(v)
                {
                    self.backgrounded.insert(id.clone());
                    out.push(AgentEvent::SubagentStarted {
                        id,
                        label: String::new(),
                        subagent_type: String::new(),
                        parent_id: None,
                        backgrounded: true,
                    });
                }
                if let Some(status) = v["patch"]["status"].as_str()
                    && task_terminal(status)
                    && let Some(id) = self.task_subagent_id(v)
                {
                    self.backgrounded.remove(&id);
                    out.push(AgentEvent::SubagentFinished { id, failed: task_failed(status) });
                }
            }
            Some("task_notification") => {
                if let Some(id) = self.task_subagent_id(v).or_else(|| {
                    v.get("tool_use_id").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string)
                }) {
                    let status = v.get("status").and_then(Value::as_str).unwrap_or("completed");
                    self.backgrounded.remove(&id);
                    out.push(AgentEvent::SubagentFinished { id, failed: task_failed(status) });
                }
            }
            Some("background_tasks_changed") => {
                if let Some(tasks) = v.get("tasks").and_then(Value::as_array) {
                    for task in tasks {
                        self.on_task_started(task, out);
                    }
                }
            }
            _ => {}
        }
    }

    fn on_task_started(&mut self, v: &Value, out: &mut Vec<AgentEvent>) {
        if v.get("ambient").and_then(Value::as_bool) == Some(true)
            || v.get("skip_transcript").and_then(Value::as_bool) == Some(true)
        {
            return;
        }
        if !is_local_agent_task(v) {
            return;
        }
        let Some(task_id) = v.get("task_id").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            return;
        };
        let id = v
            .get("tool_use_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(task_id)
            .to_string();
        self.task_ids.insert(task_id.to_string(), id.clone());
        let backgrounded = v
            .get("is_backgrounded")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| v.get("task_type").and_then(Value::as_str) == Some("local_agent"));
        if backgrounded {
            self.backgrounded.insert(id.clone());
        }
        let subagent_type = v.get("subagent_type").and_then(Value::as_str).unwrap_or("").to_string();
        let label = v
            .get("description")
            .and_then(Value::as_str)
            .or_else(|| v.get("prompt").and_then(Value::as_str))
            .filter(|s| !s.is_empty())
            .map(short_label)
            .unwrap_or_else(|| {
                if subagent_type.is_empty() { "Subagent".into() } else { subagent_type.clone() }
            });
        let parent_id = v
            .get("parent_task_id")
            .and_then(Value::as_str)
            .and_then(|pid| self.task_ids.get(pid).cloned());
        out.push(AgentEvent::SubagentStarted { id, label, subagent_type, parent_id, backgrounded });
    }

    fn task_subagent_id(&self, v: &Value) -> Option<String> {
        let task_id = v.get("task_id").and_then(Value::as_str).filter(|s| !s.is_empty())?;
        self.task_ids.get(task_id).cloned().or_else(|| {
            v.get("tool_use_id").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string)
        })
    }
}

/// Tokens of the prompt sent to the model: `input + cache_creation + cache_read`.
fn prompt_tokens(usage: &Value) -> Option<u64> {
    let fields = [
        "input_tokens",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
    ];
    if !fields.iter().any(|f| usage[*f].is_u64()) {
        return None;
    }
    Some(fields.iter().filter_map(|f| usage[*f].as_u64()).sum())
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

/// Claude Code names the subagent tool `Agent` (current) or `Task` (older / init list).
fn is_subagent_tool(name: &str) -> bool {
    name.eq_ignore_ascii_case("Agent") || name.eq_ignore_ascii_case("Task")
}

fn parent_tool_use_id(v: &Value) -> Option<String> {
    v.get("parent_tool_use_id").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string)
}

fn is_local_agent_task(v: &Value) -> bool {
    v.get("task_type").and_then(Value::as_str) == Some("local_agent")
        || v.get("subagent_type").and_then(Value::as_str).is_some_and(|s| !s.is_empty())
}

fn task_terminal(status: &str) -> bool {
    matches!(status, "completed" | "killed" | "stopped" | "failed" | "error")
}

fn task_failed(status: &str) -> bool {
    matches!(status, "killed" | "stopped" | "failed" | "error")
}

fn short_label(s: &str) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > 80 {
        format!("{}…", flat.chars().take(80).collect::<String>())
    } else {
        flat
    }
}

fn subagent_meta(input: &Value) -> (String, String) {
    let subagent_type = input.get("subagent_type").and_then(Value::as_str).unwrap_or("").to_string();
    let label = input
        .get("description")
        .and_then(Value::as_str)
        .or_else(|| input.get("prompt").and_then(Value::as_str))
        .or_else(|| input.get("name").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(short_label)
        .unwrap_or_else(|| {
            if subagent_type.is_empty() { "Subagent".into() } else { subagent_type.clone() }
        });
    (label, subagent_type)
}

fn summarize_input(tool: &str, input: &Value) -> String {
    match tool {
        ASK_TOOL => return questions(input).into_iter().next().map(|q| q.text).unwrap_or_default(),
        PLAN_TOOL => return "Plan à valider".into(),
        _ => {}
    }
    if let Some(summary) = agentdeck_core::browser_summary(tool, input).or_else(|| agentdeck_core::agents_summary(tool, input)) {
        return summary;
    }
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

/// User message with image blocks first, then the text block (omitted when empty).
/// `images` holds `(media_type, raw bytes)`.
pub fn user_message_with_images_line(text: &str, images: &[(String, Vec<u8>)]) -> String {
    let mut content: Vec<Value> = images
        .iter()
        .map(|(media_type, bytes)| {
            json!({
                "type": "image",
                "source": {"type": "base64", "media_type": media_type, "data": base64_encode(bytes)},
            })
        })
        .collect();
    if !text.is_empty() {
        content.push(json!({"type": "text", "text": text}));
    }
    json!({"type":"user","message":{"role":"user","content":content}}).to_string()
}

/// Standard base64 (RFC 4648) with `=` padding.
pub fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { ALPHABET[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { ALPHABET[n as usize & 63] as char } else { '=' });
    }
    out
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
        ApprovalDecision::Answer { answers } => {
            let mut input = pending.map(|p| p.input.clone()).unwrap_or_else(|| json!({}));
            let answers: serde_json::Map<String, Value> =
                answers.iter().map(|(q, a)| (q.clone(), json!(a.join(", ")))).collect();
            input["answers"] = Value::Object(answers);
            json!({"behavior": "allow", "updatedInput": input})
        }
        ApprovalDecision::Deny { message } => json!({
            "behavior": "deny",
            "message": message.clone().unwrap_or_else(|| "Denied by user".into()),
        }),
    };
    json!({"type":"control_response","response":{"subtype":"success","request_id":request_id,"response":response}})
        .to_string()
}

/// Informational CLI line such as `[claude-code:unrecognized_model] {..}`: not a failure.
pub fn is_cli_notice(line: &str) -> bool {
    line.trim_start().starts_with("[claude-code:")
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
        let evs = m.map_line(l);
        assert!(evs.iter().all(|e| !matches!(e, AgentEvent::TextDelta { .. })));
        assert!(evs.iter().any(|e| matches!(e, AgentEvent::SubagentProgress { id } if id == "toolu_1")));
    }

    fn fold_running(evs: &[AgentEvent]) -> Vec<String> {
        let mut running = Vec::new();
        for e in evs {
            match e {
                AgentEvent::SubagentStarted { id, .. } => {
                    if !running.iter().any(|r| r == id) {
                        running.push(id.clone());
                    }
                }
                AgentEvent::SubagentFinished { id, .. } => running.retain(|r| r != id),
                _ => {}
            }
        }
        running
    }

    #[test]
    fn one_agent_subagent_starts_and_finishes_on_tool_result() {
        let fixture = r#"
{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":"toolu_a","name":"Agent","input":{"description":"Review auth","subagent_type":"Explore","prompt":"look at auth"}}]}}
{"type":"assistant","parent_tool_use_id":"toolu_a","message":{"content":[{"type":"tool_use","id":"toolu_g","name":"Grep","input":{"pattern":"login"}}]}}
{"type":"user","parent_tool_use_id":null,"message":{"content":[{"type":"tool_result","tool_use_id":"toolu_a","content":"done","is_error":false}]}}
{"type":"result","subtype":"success","is_error":false}
"#;
        let (evs, _) = run(fixture);
        assert!(evs.iter().any(|e| matches!(e, AgentEvent::ToolCall { name, .. } if name == "Agent")));
        assert!(evs.iter().any(|e| matches!(
            e,
            AgentEvent::SubagentStarted { id, label, subagent_type, parent_id, .. }
                if id == "toolu_a" && label == "Review auth" && subagent_type == "Explore" && parent_id.is_none()
        )));
        assert!(evs.iter().any(|e| matches!(e, AgentEvent::SubagentProgress { id } if id == "toolu_a")));
        assert!(evs.iter().any(|e| matches!(e, AgentEvent::SubagentFinished { id, failed } if id == "toolu_a" && !failed)));
        assert!(fold_running(&evs).is_empty());
        let started = evs.iter().position(|e| matches!(e, AgentEvent::SubagentStarted { .. })).unwrap();
        let finished = evs.iter().position(|e| matches!(e, AgentEvent::SubagentFinished { id, .. } if id == "toolu_a")).unwrap();
        assert!(started < finished);
        let mid: Vec<_> = evs[..=started].to_vec();
        assert_eq!(fold_running(&mid), vec!["toolu_a".to_string()]);
    }

    #[test]
    fn concurrent_agent_and_task_subagents_track_independently() {
        let fixture = r#"
{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_1","name":"Agent","input":{"description":"Scan api","subagent_type":"Explore"}},{"type":"tool_use","id":"toolu_2","name":"Task","input":{"description":"Write tests","subagent_type":"general-purpose"}}]}}
{"type":"user","parent_tool_use_id":"toolu_1","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_g","content":"hit","is_error":false}]}}
{"type":"assistant","parent_tool_use_id":"toolu_2","message":{"content":[{"type":"text","text":"working"}]}}
{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"ok","is_error":false}]}}
{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_2","content":"boom","is_error":true}]}}
{"type":"result","subtype":"success","is_error":false}
"#;
        let (evs, _) = run(fixture);
        let starts: Vec<_> = evs
            .iter()
            .filter_map(|e| match e {
                AgentEvent::SubagentStarted { id, label, .. } => Some((id.as_str(), label.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(starts, vec![("toolu_1", "Scan api"), ("toolu_2", "Write tests")]);
        assert!(evs.iter().any(|e| matches!(e, AgentEvent::SubagentProgress { id } if id == "toolu_1")));
        assert!(evs.iter().any(|e| matches!(e, AgentEvent::SubagentProgress { id } if id == "toolu_2")));
        assert!(evs.iter().any(|e| matches!(e, AgentEvent::SubagentFinished { id, failed } if id == "toolu_1" && !failed)));
        assert!(evs.iter().any(|e| matches!(e, AgentEvent::SubagentFinished { id, failed } if id == "toolu_2" && *failed)));
        let after_spawn: Vec<AgentEvent> = evs
            .iter()
            .take_while(|e| !matches!(e, AgentEvent::SubagentProgress { .. }))
            .cloned()
            .collect();
        assert_eq!(fold_running(&after_spawn), vec!["toolu_1".to_string(), "toolu_2".to_string()]);
        assert!(fold_running(&evs).is_empty());
    }

    #[test]
    fn nested_agent_tool_use_starts_child_subagent() {
        let fixture = r#"
{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_p","name":"Agent","input":{"description":"Parent agent"}}]}}
{"type":"assistant","parent_tool_use_id":"toolu_p","message":{"content":[{"type":"tool_use","id":"toolu_c","name":"Task","input":{"description":"Child task","subagent_type":"Explore"}}]}}
"#;
        let (evs, _) = run(fixture);
        assert!(evs.iter().any(|e| matches!(
            e,
            AgentEvent::SubagentStarted { id, parent_id, .. } if id == "toolu_c" && parent_id.as_deref() == Some("toolu_p")
        )));
        assert_eq!(fold_running(&evs), vec!["toolu_p".to_string(), "toolu_c".to_string()]);
    }

    #[test]
    fn background_agent_stays_running_after_tool_result_and_turn_end() {
        let fixture = r#"
{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_bg","name":"Agent","input":{"description":"Scan api","subagent_type":"Explore","run_in_background":true}}]}}
{"type":"system","subtype":"task_started","task_id":"a1","tool_use_id":"toolu_bg","description":"Scan api","subagent_type":"Explore","is_backgrounded":true,"task_type":"local_agent"}
{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_bg","content":"Async agent launched","is_error":false}]}}
{"type":"result","subtype":"success","is_error":false}
{"type":"system","subtype":"task_progress","task_id":"a1","last_tool_name":"Grep"}
{"type":"system","subtype":"task_notification","task_id":"a1","tool_use_id":"toolu_bg","status":"completed","summary":"done"}
"#;
        let (evs, _) = run(fixture);
        assert!(evs.iter().any(|e| matches!(
            e,
            AgentEvent::SubagentStarted { id, backgrounded, .. } if id == "toolu_bg" && *backgrounded
        )));
        let after_result: Vec<_> = evs
            .iter()
            .take_while(|e| !matches!(e, AgentEvent::TurnCompleted { .. }))
            .cloned()
            .collect();
        assert_eq!(fold_running(&after_result), vec!["toolu_bg".to_string()]);
        let after_turn: Vec<_> = evs
            .iter()
            .take_while(|e| !matches!(e, AgentEvent::SubagentProgress { .. }))
            .cloned()
            .collect();
        assert_eq!(fold_running(&after_turn), vec!["toolu_bg".to_string()]);
        assert!(evs.iter().any(|e| matches!(e, AgentEvent::SubagentProgress { id } if id == "toolu_bg")));
        assert!(evs.iter().any(|e| matches!(
            e,
            AgentEvent::SubagentFinished { id, failed } if id == "toolu_bg" && !failed
        )));
        assert!(fold_running(&evs).is_empty());
    }

    #[test]
    fn concurrent_background_agents_finish_independently() {
        let fixture = r#"
{"type":"system","subtype":"task_started","task_id":"a1","tool_use_id":"toolu_1","description":"Scan api","subagent_type":"Explore","is_backgrounded":true,"task_type":"local_agent"}
{"type":"system","subtype":"task_started","task_id":"a2","tool_use_id":"toolu_2","description":"Write tests","subagent_type":"general-purpose","is_backgrounded":true,"task_type":"local_agent"}
{"type":"system","subtype":"task_notification","task_id":"a1","tool_use_id":"toolu_1","status":"completed"}
{"type":"system","subtype":"task_updated","task_id":"a2","patch":{"status":"killed"}}
"#;
        let (evs, _) = run(fixture);
        let starts: Vec<_> = evs
            .iter()
            .filter_map(|e| match e {
                AgentEvent::SubagentStarted { id, label, .. } => Some((id.as_str(), label.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(starts, vec![("toolu_1", "Scan api"), ("toolu_2", "Write tests")]);
        let after_first: Vec<_> = evs
            .iter()
            .take_while(|e| !matches!(e, AgentEvent::SubagentFinished { id, .. } if id == "toolu_1"))
            .cloned()
            .collect();
        assert_eq!(fold_running(&after_first), vec!["toolu_1".to_string(), "toolu_2".to_string()]);
        assert!(evs.iter().any(|e| matches!(
            e,
            AgentEvent::SubagentFinished { id, failed } if id == "toolu_2" && *failed
        )));
        assert!(fold_running(&evs).is_empty());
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
    fn answers_go_back_under_their_question() {
        let p = Pending { input: json!({"questions": [{"question": "Où ?"}]}), suggestions: None };
        let answer = ApprovalDecision::Answer { answers: vec![("Où ?".into(), vec!["Ici".into(), "Là".into()])] };
        let v: Value = serde_json::from_str(&approval_line("r1", &answer, Some(&p))).unwrap();
        let r = &v["response"]["response"];
        assert_eq!(r["behavior"], "allow");
        assert_eq!(r["updatedInput"]["answers"]["Où ?"], "Ici, Là");
        assert_eq!(r["updatedInput"]["questions"][0]["question"], "Où ?");
        for level in [crate::PermissionLevel::AllowAll, crate::PermissionLevel::AcceptEdits] {
            assert!([ASK_TOOL, PLAN_TOOL].iter().all(|tool| !crate::should_auto_approve(level, tool, &Value::Null)));
        }
    }

    #[test]
    fn task_tools_keep_one_list() {
        let mut m = Mapper::new(PendingMap::default());
        let mut call = |line: Value| m.map_line(&line.to_string());
        let used = |id: &str, name: &str, input: Value| json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":id,"name":name,"input":input}]}});
        let done = |id: &str, text: &str| json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":id,"content":text}]}});
        let list = |evs: Vec<AgentEvent>| evs.into_iter().find_map(|e| if let AgentEvent::Tasks { items } = e { Some(items) } else { None });
        assert!(call(used("a", "TaskCreate", json!({"subject": "Lire"}))).is_empty());
        let items = list(call(done("a", "Task #1 created successfully: Lire"))).unwrap();
        assert_eq!(items, [TaskItem { text: "Lire".into(), state: TaskState::Pending }]);
        let items = list(call(used("b", "TaskUpdate", json!({"taskId": "1", "status": "in_progress"})))).unwrap();
        assert_eq!(items[0].state, TaskState::Active);
        let items = list(call(used("c", "TodoWrite", json!({"todos": [{"content": "x", "status": "completed"}, {"content": "y", "status": "pending"}]})))).unwrap();
        assert_eq!(items.iter().map(|t| t.state).collect::<Vec<_>>(), [TaskState::Done, TaskState::Pending]);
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

    #[test]
    fn extracts_context_usage_from_assistant_and_result() {
        let (evs, _) = run(include_str!(
            "../../../docs/fixtures/claude-text-turn.jsonl"
        ));
        let usages: Vec<ContextUsage> = evs
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ContextUsage(c) => Some(*c),
                _ => None,
            })
            .collect();
        // message_start, assistant, result
        assert!(usages.len() >= 2);
        assert!(usages.iter().all(|c| c.used_tokens == 42457));
        assert_eq!(usages[0].context_window, DEFAULT_CONTEXT_WINDOW);
        let last = usages.last().unwrap();
        assert_eq!(last.used_tokens, 42457);
        assert_eq!(last.context_window, 1_000_000);
        // emitted before TurnCompleted so the UI has it when the turn ends
        let pos_ctx = evs
            .iter()
            .rposition(|e| matches!(e, AgentEvent::ContextUsage(_)))
            .unwrap();
        let pos_done = evs
            .iter()
            .position(|e| matches!(e, AgentEvent::TurnCompleted { .. }))
            .unwrap();
        assert!(pos_ctx < pos_done);
    }

    #[test]
    fn multi_step_turn_context_tracks_latest_assistant_not_cumulative_result() {
        let (evs, _) = run(include_str!(
            "../../../docs/fixtures/claude-approval-turn.jsonl"
        ));
        let usages: Vec<ContextUsage> = evs
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ContextUsage(c) => Some(*c),
                _ => None,
            })
            .collect();
        assert!(usages.len() >= 2);
        // First assistant request: 2 + 46850 + 0
        assert_eq!(usages[0].used_tokens, 46_852);
        // Latest assistant request: 2 + 5184 + 46850
        let latest_assistant = 52_036;
        // result.usage is the billed sum: 4 + 52034 + 46850
        let cumulative_result = 98_888;
        let last = usages.last().unwrap();
        assert_eq!(last.used_tokens, latest_assistant);
        assert_ne!(last.used_tokens, cumulative_result);
        assert!(
            usages.iter().all(|c| c.used_tokens != cumulative_result),
            "context must never use cumulative result.usage"
        );
        assert_eq!(last.context_window, 1_000_000);
    }

    #[test]
    fn result_without_iterations_does_not_replace_assistant_context_with_sum() {
        let mut m = Mapper::new(Arc::new(Mutex::new(HashMap::new())));
        let assistant = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"ok"}],"usage":{"input_tokens":10,"cache_creation_input_tokens":100,"cache_read_input_tokens":1000,"output_tokens":5}},"parent_tool_use_id":null}"#;
        let result = r#"{"type":"result","subtype":"success","is_error":false,"usage":{"input_tokens":40,"cache_creation_input_tokens":400,"cache_read_input_tokens":4000,"output_tokens":50},"modelUsage":{"m":{"contextWindow":200000}}}"#;
        let first = m.map_line(assistant);
        assert!(first.iter().any(|e| matches!(e, AgentEvent::ContextUsage(c) if c.used_tokens == 1110)));
        let done = m.map_line(result);
        let last = done.iter().rev().find_map(|e| match e {
            AgentEvent::ContextUsage(c) => Some(*c),
            _ => None,
        }).expect("context on result");
        assert_eq!(last.used_tokens, 1110);
        assert_ne!(last.used_tokens, 4440);
    }

    #[test]
    fn user_message_with_images_encodes_base64_blocks() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64_encode(&[0xff, 0xfe, 0x00]), "//4A");

        let line = user_message_with_images_line(
            "what is this?",
            &[("image/png".into(), b"foobar".to_vec())],
        );
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["type"], "user");
        assert_eq!(v["message"]["role"], "user");
        let content = v["message"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(content[0]["type"], "image");
        assert_eq!(content[0]["source"]["type"], "base64");
        assert_eq!(content[0]["source"]["media_type"], "image/png");
        assert_eq!(content[0]["source"]["data"], "Zm9vYmFy");
        assert_eq!(content[1]["type"], "text");
        assert_eq!(content[1]["text"], "what is this?");

        let only_image =
            user_message_with_images_line("", &[("image/jpeg".into(), vec![1, 2, 3])]);
        let v: Value = serde_json::from_str(&only_image).unwrap();
        let content = v["message"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 1);
        assert_eq!(content[0]["type"], "image");
    }

    #[test]
    fn cli_notice_is_not_an_error() {
        let line = r#"[claude-code:unrecognized_model] {"model":"claude-opus-5-6","query_source":"sdk"}"#;
        assert!(is_cli_notice(line));
        assert!(!is_cli_notice("API error"));
        assert!(Mapper::new(Default::default()).map_line(line).is_empty());
    }
}
