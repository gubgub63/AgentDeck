//! Spawns the agent, opens a session and passes messages both ways.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use agentdeck_codex::rpc::{self, Incoming, Requests, RpcError};
use agentdeck_core::{
    AgentEvent, AgentKind, ApprovalDecision, Command, ContextUsage, ImageAttachment, ModelInfo, PermissionLevel, SessionConfig,
    SessionHandle,
};
use agentdeck_core::platform;
use anyhow::Context;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::mpsc;

use crate::mapping::{self, ModelSwitch};

/// Code of an answer that asks to log in first.
const AUTH_REQUIRED: i64 = -32000;

#[derive(Debug)]
enum Pending {
    Initialize,
    Authenticate,
    NewSession,
    LoadSession,
    Prompt,
    Other,
}

enum Line {
    Out(String),
    Closed,
}

struct Driver {
    kind: AgentKind,
    stdin: ChildStdin,
    events: mpsc::UnboundedSender<AgentEvent>,
    reqs: Requests<Pending>,
    config: SessionConfig,
    session: Option<String>,
    /// How to log in, as the agent says it.
    login: Option<String>,
    /// `login` was tried for the session being opened.
    login_tried: bool,
    /// The session could not be opened: the next message tries again.
    failed: bool,
    /// Old messages come back while a session loads: the app already has them.
    loading: bool,
    models: Vec<ModelInfo>,
    model: Option<String>,
    switch: Option<ModelSwitch>,
    /// The session as the agent described it, for its modes.
    described: Value,
    /// Text of the message being written.
    text: String,
    /// Tool calls that have not ended.
    tools: HashMap<String, Value>,
    approvals: HashMap<String, (Value, Value)>,
    queue: VecDeque<Command>,
    ready: bool,
}

pub fn start(kind: AgentKind, bin: PathBuf, args: &[&str], config: SessionConfig) -> anyhow::Result<SessionHandle> {
    platform::check_folder(&bin, &config.cwd)?;
    let mut child = platform::tokio_command(&bin)
        .args(args)
        .current_dir(&config.cwd)
        // Cursor would open a login page unasked and wait for it: the app offers to log in instead.
        .env("NO_OPEN_BROWSER", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("cannot spawn {}", bin.display()))?;
    let tree = platform::Tree::of(child.id(), &config.cwd);
    let stdin = child.stdin.take().context("no stdin")?;
    let stdout = child.stdout.take().context("no stdout")?;
    let (commands, cmd_rx) = mpsc::unbounded_channel();
    let (ev_tx, events) = mpsc::unbounded_channel();
    let (line_tx, line_rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(l)) = lines.next_line().await {
            if line_tx.send(Line::Out(l)).is_err() {
                return;
            }
        }
        let _ = line_tx.send(Line::Closed);
    });
    let driver = Driver {
        kind,
        stdin,
        events: ev_tx,
        reqs: Requests::default(),
        session: None,
        login: None,
        login_tried: false,
        failed: false,
        loading: false,
        models: Vec::new(),
        model: config.model.clone(),
        config,
        switch: None,
        described: Value::Null,
        text: String::new(),
        tools: HashMap::new(),
        approvals: HashMap::new(),
        queue: VecDeque::new(),
        ready: false,
    };
    tokio::spawn(async move {
        run(child, tree, driver, cmd_rx, line_rx).await;
    });
    Ok(SessionHandle { kind, commands, events })
}

async fn run(
    mut child: Child,
    tree: platform::Tree,
    mut d: Driver,
    mut commands: mpsc::UnboundedReceiver<Command>,
    mut lines: mpsc::UnboundedReceiver<Line>,
) {
    d.request(
        Pending::Initialize,
        "initialize",
        json!({
            "protocolVersion": 1,
            "clientCapabilities": {"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false},
            "clientInfo": {"name": "agentdeck", "title": "AgentDeck", "version": env!("CARGO_PKG_VERSION")},
        }),
    )
    .await;
    loop {
        tokio::select! {
            command = commands.recv() => match command {
                Some(Command::Shutdown) | None => break,
                Some(c) => d.command(c).await,
            },
            line = lines.recv() => match line {
                Some(Line::Out(l)) => d.line(&l).await,
                Some(Line::Closed) | None => break,
            },
        }
    }
    d.flush_text();
    let events = d.events.clone();
    let _ = d.stdin.shutdown().await;
    drop(d);
    // Windows gives more: past it the whole job dies, the agent's dev servers with it.
    let grace = Duration::from_millis(if cfg!(windows) { 5000 } else { 500 });
    let code = match tokio::time::timeout(grace, child.wait()).await {
        Ok(Ok(status)) => status.code(),
        _ => {
            tree.kill();
            let _ = child.kill().await;
            None
        }
    };
    let _ = events.send(AgentEvent::Exited { code });
}

impl Driver {
    fn emit(&self, event: AgentEvent) {
        let _ = self.events.send(event);
    }

    async fn write(&mut self, line: String) {
        // A child that is gone ends the session through its stdout.
        let _ = self.stdin.write_all(format!("{line}\n").as_bytes()).await;
        let _ = self.stdin.flush().await;
    }

    async fn request(&mut self, kind: Pending, method: &str, params: Value) {
        let line = self.reqs.request(kind, method, params);
        self.write(line).await;
    }

    async fn open(&mut self) {
        let mut params = json!({"cwd": self.config.cwd, "mcpServers": mapping::servers(&self.config.tool_servers)});
        match self.config.resume.clone() {
            Some(id) => {
                params["sessionId"] = id.into();
                self.loading = true;
                self.request(Pending::LoadSession, "session/load", params).await;
            }
            None => self.request(Pending::NewSession, "session/new", params).await,
        }
    }

    async fn command(&mut self, command: Command) {
        let waits = matches!(command, Command::SendMessage(_) | Command::SendMessageWithImages { .. });
        if waits && !self.ready {
            self.queue.push_back(command);
            if std::mem::take(&mut self.failed) {
                self.login_tried = false;
                self.open().await;
            }
            return;
        }
        match command {
            Command::SendMessage(text) => self.prompt(&text, &[]).await,
            Command::SendMessageWithImages { text, images } => self.prompt(&text, &images).await,
            Command::Approve { request_id, decision } => self.approve(&request_id, &decision).await,
            Command::Interrupt => {
                if let Some(session) = self.session.clone() {
                    // Pending requests must be answered, the protocol says.
                    let ids: Vec<String> = self.approvals.keys().cloned().collect();
                    for id in ids {
                        if let Some((raw, _)) = self.approvals.remove(&id) {
                            self.write(rpc::response(&raw, json!({"outcome": {"outcome": "cancelled"}}))).await;
                        }
                    }
                    self.write(rpc::notification("session/cancel", Some(json!({"sessionId": session})))).await;
                }
            }
            Command::SetModel { model, .. } => {
                self.model = Some(model.clone());
                self.send_model().await;
                self.emit(AgentEvent::ModelChanged { model, effort: None });
            }
            Command::SetPermission { permission } => {
                let was = std::mem::replace(&mut self.config.permission, permission);
                if (was == PermissionLevel::Plan) != (permission == PermissionLevel::Plan) {
                    self.send_mode().await;
                }
                let free = self.approvals.iter().filter(|(_, (_, p))| mapping::is_free(permission, p));
                let free: Vec<String> = free.map(|(id, _)| id.clone()).collect();
                for id in free {
                    self.approve(&id, &ApprovalDecision::Allow).await;
                }
            }
            Command::Shutdown => {}
        }
    }

    async fn prompt(&mut self, text: &str, images: &[ImageAttachment]) {
        let Some(session) = self.session.clone() else { return };
        self.emit(AgentEvent::TurnStarted);
        let prompt = mapping::prompt(text, images);
        self.request(Pending::Prompt, "session/prompt", json!({"sessionId": session, "prompt": prompt})).await;
    }

    async fn approve(&mut self, id: &str, decision: &ApprovalDecision) {
        if let Some((raw, params)) = self.approvals.remove(id) {
            self.write(rpc::response(&raw, mapping::outcome(decision, &params))).await;
        }
    }

    /// Tell the agent the model the user picked, if it is one of its own.
    async fn send_model(&mut self) {
        let (Some(session), Some(model), Some(switch)) = (self.session.clone(), self.model.clone(), self.switch.clone()) else { return };
        if !self.models.iter().any(|m| m.id == model) {
            return;
        }
        match switch {
            ModelSwitch::SetModel => {
                self.request(Pending::Other, "session/set_model", json!({"sessionId": session, "modelId": model})).await
            }
            ModelSwitch::Option(id) => {
                let params = json!({"sessionId": session, "configId": id, "value": model});
                self.request(Pending::Other, "session/set_config_option", params).await
            }
        }
    }

    async fn send_mode(&mut self) {
        let plan = self.config.permission == PermissionLevel::Plan;
        if let (Some(session), Some(mode)) = (self.session.clone(), mapping::mode(&self.described, plan)) {
            self.request(Pending::Other, "session/set_mode", json!({"sessionId": session, "modeId": mode})).await;
        }
    }

    async fn line(&mut self, line: &str) {
        match rpc::parse_line(line) {
            Some(Incoming::Response { id, result }) => {
                if let Some(kind) = self.reqs.take(id) {
                    self.answer(kind, result).await;
                }
            }
            Some(Incoming::ServerRequest { id, method, params }) if method == "session/request_permission" => {
                if mapping::is_free(self.config.permission, &params) {
                    self.write(rpc::response(&id, mapping::outcome(&ApprovalDecision::Allow, &params))).await;
                    return;
                }
                self.flush_text();
                let key = id.to_string();
                self.emit(AgentEvent::ApprovalRequested(mapping::approval(&key, &params)));
                self.approvals.insert(key, (id, params));
            }
            Some(Incoming::ServerRequest { id, method, .. }) => {
                self.write(rpc::error_response(&id, -32601, &format!("unsupported request: {method}"))).await;
            }
            Some(Incoming::Notification { method, params }) if method == "session/update" => self.update(&params["update"]),
            Some(Incoming::Notification { .. }) | None => {}
        }
    }

    async fn answer(&mut self, kind: Pending, result: Result<Value, RpcError>) {
        match (kind, result) {
            (Pending::Initialize, Ok(v)) => {
                self.login = v["authMethods"][0]["id"].as_str().map(str::to_string);
                self.open().await;
            }
            (Pending::Authenticate, Ok(_)) => self.open().await,
            (Pending::NewSession, Ok(v)) => {
                let Some(id) = v["sessionId"].as_str() else {
                    return self.emit(AgentEvent::Error { message: "session/new: no sessionId".into() });
                };
                self.opened(id.to_string(), v).await;
            }
            (Pending::LoadSession, Ok(v)) => {
                self.loading = false;
                let id = self.config.resume.clone().unwrap_or_default();
                self.opened(id, v).await;
            }
            // Logged in from a terminal, some agents still want to be told to use it.
            (Pending::NewSession | Pending::LoadSession, Err(e)) if e.code == AUTH_REQUIRED && self.login.is_some() && !self.login_tried => {
                self.login_tried = true;
                self.request(Pending::Authenticate, "authenticate", json!({"methodId": self.login})).await;
            }
            // The agent has lost this conversation: go on in a new one.
            (Pending::LoadSession, Err(e)) if e.code != AUTH_REQUIRED => {
                self.loading = false;
                self.config.resume = None;
                self.emit(AgentEvent::Error { message: format!("{} no longer has this conversation: it starts afresh", self.kind) });
                self.open().await;
            }
            (kind @ (Pending::Authenticate | Pending::NewSession | Pending::LoadSession), Err(e)) => {
                self.loading = false;
                let message = if matches!(kind, Pending::Authenticate) {
                    // Its text can be a bare "Invalid params".
                    format!("{} is not logged in", self.kind)
                } else if e.code == AUTH_REQUIRED || e.message.to_lowercase().contains("auth") {
                    format!("not logged in: {}", e.message)
                } else {
                    e.message
                };
                self.queue.clear();
                self.failed = true;
                self.emit(AgentEvent::TurnCompleted { is_error: true, error: Some(message) });
            }
            (Pending::Prompt, result) => {
                self.flush_text();
                self.end_tools();
                let error = match result {
                    Ok(v) if v["stopReason"] == "refusal" => Some("the agent refused to go on".to_string()),
                    Ok(_) => None,
                    Err(e) => Some(e.message),
                };
                self.emit(AgentEvent::TurnCompleted { is_error: error.is_some(), error });
            }
            (Pending::Initialize, Err(e)) => self.emit(AgentEvent::Error { message: format!("{}: {}", self.kind, e.message) }),
            (Pending::Other, Err(e)) => self.emit(AgentEvent::Error { message: e.message }),
            (Pending::Other, Ok(_)) => {}
        }
    }

    async fn opened(&mut self, id: String, session: Value) {
        self.session = Some(id.clone());
        let mut current = None;
        if let Some((models, now, switch)) = mapping::models(&session) {
            self.models = models.clone();
            self.switch = Some(switch);
            current = Some(now);
            self.emit(AgentEvent::AvailableModels { models });
        }
        self.described = session;
        let wanted = self.model.clone().filter(|m| self.models.iter().any(|x| x.id == *m));
        if wanted.is_some() && wanted != current {
            self.send_model().await;
        }
        if self.config.permission == PermissionLevel::Plan {
            self.send_mode().await;
        }
        self.emit(AgentEvent::SessionStarted { session_id: id, model: wanted.or(current) });
        self.ready = true;
        while let Some(command) = self.queue.pop_front() {
            Box::pin(self.command(command)).await;
        }
    }

    /// The message being written is complete.
    fn flush_text(&mut self) {
        let text = std::mem::take(&mut self.text);
        if !text.is_empty() {
            self.emit(AgentEvent::AssistantMessage { text });
        }
    }

    /// A turn that ends takes its tools with it, told or not.
    fn end_tools(&mut self) {
        for (id, call) in std::mem::take(&mut self.tools) {
            self.emit(AgentEvent::ToolResult { id, output: mapping::output(&call), is_error: false });
        }
    }

    fn update(&mut self, update: &Value) {
        let what = update["sessionUpdate"].as_str().unwrap_or_default();
        if what == "available_commands_update" {
            return self.emit(AgentEvent::Completions { items: mapping::commands(update) });
        }
        if self.loading {
            return;
        }
        match what {
            "agent_message_chunk" => {
                if let Some(text) = update["content"]["text"].as_str() {
                    self.text.push_str(text);
                    self.emit(AgentEvent::TextDelta { text: text.into() });
                }
            }
            "tool_call" => {
                self.flush_text();
                let Some(id) = update["toolCallId"].as_str() else { return };
                let (name, input) = mapping::tool(update);
                self.emit(AgentEvent::ToolCall { id: id.into(), name, input });
                self.tools.insert(id.into(), update.clone());
                self.end_tool(id);
            }
            "tool_call_update" => {
                let Some(id) = update["toolCallId"].as_str() else { return };
                let Some(call) = self.tools.get_mut(id) else { return };
                for (key, value) in update.as_object().into_iter().flatten().filter(|(_, v)| !v.is_null()) {
                    call[key] = value.clone();
                }
                self.end_tool(id);
            }
            "plan" => self.emit(AgentEvent::Tasks { items: mapping::plan(update) }),
            "usage_update" => {
                if let (Some(used_tokens), Some(context_window)) = (update["used"].as_u64(), update["size"].as_u64()) {
                    self.emit(AgentEvent::ContextUsage(ContextUsage { used_tokens, context_window }));
                }
            }
            _ => {}
        }
    }

    fn end_tool(&mut self, id: &str) {
        let status = self.tools.get(id).and_then(|c| c["status"].as_str()).unwrap_or_default();
        if !matches!(status, "completed" | "failed") {
            return;
        }
        let is_error = status == "failed";
        if let Some(call) = self.tools.remove(id) {
            self.emit(AgentEvent::ToolResult { id: id.into(), output: mapping::output(&call), is_error });
        }
    }
}

// Its fake agent is a shell script.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    const FAKE: &str = r##"#!/bin/sh
say() { printf '%s\n' "$1"; }
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*) say '{"jsonrpc":"2.0","id":'$id',"result":{"protocolVersion":1,"authMethods":[{"id":"login"}]}}';;
    *'"authenticate"'*) touch logged; say '{"jsonrpc":"2.0","id":'$id',"result":{}}';;
    *'"session/new"'*)
      if [ -f logged ]; then say '{"jsonrpc":"2.0","id":'$id',"result":{"sessionId":"s1","models":{"currentModelId":"a","availableModels":[{"modelId":"a"},{"modelId":"b"}]}}}'
      else say '{"jsonrpc":"2.0","id":'$id',"error":{"code":-32000,"message":"Authentication required"}}'; fi;;
    *'"session/set_model"'*) printf '%s' "$line" > model; say '{"jsonrpc":"2.0","id":'$id',"result":{}}';;
    *'"session/prompt"'*) prompt=$id
      say '{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Je "}}}}'
      say '{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"teste"}}}}'
      say '{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"tool_call","toolCallId":"t","title":"npm test","kind":"execute","status":"pending"}}}'
      say '{"jsonrpc":"2.0","id":77,"method":"session/request_permission","params":{"toolCall":{"toolCallId":"t","title":"npm test","kind":"execute"},"options":[{"optionId":"yes","kind":"allow_once"}]}}';;
    *'"optionId":"yes"'*)
      say '{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"tool_call_update","toolCallId":"t","status":"completed","rawOutput":{"content":"ok"}}}}'
      say '{"jsonrpc":"2.0","id":'$prompt',"result":{"stopReason":"end_turn"}}';;
  esac
done
"##;

    fn fake(name: &str, script: &str) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("agentdeck-acp-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("agent");
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        (dir, bin)
    }

    #[tokio::test]
    async fn a_refused_login_is_said_in_words_the_app_knows() {
        let script = FAKE.replace(r#"touch logged; say '{"jsonrpc":"2.0","id":'$id',"result":{}}'"#, r#"say '{"jsonrpc":"2.0","id":'$id',"error":{"code":-32602,"message":"Invalid params"}}'"#);
        assert_ne!(script, FAKE);
        let (dir, bin) = fake("refused", &script);
        let mut session = start(AgentKind::Cursor, bin, &[], SessionConfig::new(&dir)).unwrap();
        let event = tokio::time::timeout(Duration::from_secs(10), session.events.recv()).await.unwrap().unwrap();
        let AgentEvent::TurnCompleted { is_error: true, error: Some(message) } = event else { panic!("{event:?}") };
        assert!(message.contains("not logged in"), "{message}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_turn_goes_through_login_model_tool_and_approval() {
        let (dir, bin) = fake("turn", FAKE);
        let mut config = SessionConfig::new(&dir);
        config.model = Some("b".into());
        let mut session = start(AgentKind::Cursor, bin, &[], config).unwrap();
        session.commands.send(Command::SendMessage("go".into())).unwrap();
        let mut seen = Vec::new();
        loop {
            let event = tokio::time::timeout(Duration::from_secs(10), session.events.recv()).await.unwrap().unwrap();
            seen.push(match event {
                AgentEvent::SessionStarted { session_id, model } => format!("{session_id} {}", model.unwrap()),
                AgentEvent::AssistantMessage { text } => text,
                AgentEvent::ToolCall { name, .. } => name,
                AgentEvent::ToolResult { output, is_error, .. } => format!("{output} {is_error}"),
                AgentEvent::ApprovalRequested(r) => {
                    session.commands.send(Command::Approve { request_id: r.request_id, decision: ApprovalDecision::Allow }).unwrap();
                    format!("ask {}", r.description)
                }
                AgentEvent::TurnCompleted { is_error, .. } => {
                    assert!(!is_error);
                    break;
                }
                _ => continue,
            });
        }
        assert_eq!(seen, ["s1 b", "Je teste", "Bash", "ask npm test", "ok false"]);
        assert!(std::fs::read_to_string(dir.join("model")).unwrap().contains(r#""modelId":"b""#));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
