//! Process driver: spawns `codex app-server`, runs the handshake, pumps messages.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::process::Stdio;

use agentdeck_core::{
    AgentEvent, AgentKind, ApprovalDecision, Command, CompletionItem, ModelInfo, PermissionLevel,
    SessionConfig, SessionHandle, ToolServer,
};
use agentdeck_core::platform;
use anyhow::Context;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::mpsc;

use crate::extras::{self, Skill};
use crate::mapping::{self, ApprovalKind};
use crate::rpc::{self, Incoming, Requests};

#[derive(Debug)]
enum Pending {
    Initialize,
    ModelList,
    ThreadStart,
    ThreadResume,
    TurnStart,
    SkillsList,
    McpStatusList,
    Other,
}

fn sandbox_for(p: PermissionLevel) -> &'static str {
    match p {
        PermissionLevel::Ask | PermissionLevel::Plan => "read-only",
        PermissionLevel::AcceptEdits => "workspace-write",
        PermissionLevel::AllowAll => "danger-full-access",
    }
}

fn approval_policy_for(p: PermissionLevel) -> &'static str {
    match p {
        PermissionLevel::AllowAll => "never",
        _ => "on-request",
    }
}

/// Whether an approval of this kind is already covered by the current permission level.
fn should_auto_approve(level: PermissionLevel, kind: &ApprovalKind) -> bool {
    // A question is for the user to answer, whatever the mode.
    if *kind == ApprovalKind::Question {
        return false;
    }
    match level {
        PermissionLevel::AllowAll => true,
        PermissionLevel::AcceptEdits => {
            matches!(kind, ApprovalKind::FileChange | ApprovalKind::LegacyPatch)
        }
        PermissionLevel::Ask | PermissionLevel::Plan => false,
    }
}

/// `app-server` request for a Codex slash command typed in the composer, if it has one.
fn slash_rpc(text: &str, thread: &str) -> Option<(&'static str, Value)> {
    let rest = text.trim().strip_prefix('/')?;
    let (word, args) = match rest.find(char::is_whitespace) {
        Some(i) => (&rest[..i], rest[i..].trim()),
        None => (rest, ""),
    };
    match word.to_lowercase().as_str() {
        "compact" => Some(("thread/compact/start", json!({"threadId": thread}))),
        "review" => {
            let target = if args.is_empty() {
                json!({"type": "uncommittedChanges"})
            } else {
                json!({"type": "custom", "instructions": args})
            };
            Some(("review/start", json!({"threadId": thread, "target": target})))
        }
        _ => None,
    }
}

/// Arguments of `codex`: each tool server is one configuration override. What it says only reads
/// runs freely, the rest asks.
fn server_args(servers: &[ToolServer]) -> Vec<String> {
    // A JSON string is also a TOML one.
    let text = |s: &str| Value::from(s).to_string();
    let mut args = vec!["app-server".to_string()];
    for s in servers {
        let list: Vec<String> = s.args.iter().map(|a| text(a)).collect();
        let env: Vec<String> = s.env.iter().map(|(k, v)| format!("{k}={}", text(v))).collect();
        args.push("-c".into());
        args.push(format!(
            "mcp_servers.{}={{command={},args=[{}],env={{{}}},default_tools_approval_mode=\"writes\"}}",
            s.name,
            text(&s.command.to_string_lossy()),
            list.join(","),
            env.join(","),
        ));
    }
    args
}

pub fn start(bin: PathBuf, config: SessionConfig) -> anyhow::Result<SessionHandle> {
    platform::check_folder(&bin, &config.cwd)?;
    let mut child = platform::tokio_command(&bin)
        .args(server_args(&config.tool_servers))
        .current_dir(&config.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("cannot spawn {}", bin.display()))?;
    let tree = platform::Tree::of(child.id(), &config.cwd);
    let stdin = child.stdin.take().context("no stdin")?;
    let stdout = child.stdout.take().context("no stdout")?;
    let stderr = child.stderr.take().context("no stderr")?;

    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (ev_tx, ev_rx) = mpsc::unbounded_channel();

    // stdout/stderr readers feed one channel so the main loop stays a single select.
    let (line_tx, line_rx) = mpsc::unbounded_channel::<Line>();
    let tx = line_tx.clone();
    tokio::spawn(async move {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(l)) = lines.next_line().await {
            if tx.send(Line::Out(l)).is_err() {
                return;
            }
        }
        let _ = tx.send(Line::OutClosed);
    });
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(l)) = lines.next_line().await {
            // tracing output looks like "<ts>  INFO ..." / "WARN"; only forward real errors.
            if l.contains(" ERROR ") && line_tx.send(Line::Err(l)).is_err() {
                return;
            }
        }
    });

    tokio::spawn(async move {
        run(child, tree, stdin, config, cmd_rx, line_rx, ev_tx).await;
    });
    Ok(SessionHandle {
        kind: AgentKind::Codex,
        commands: cmd_tx,
        events: ev_rx,
    })
}

enum Line {
    Out(String),
    OutClosed,
    Err(String),
}

struct Driver {
    stdin: ChildStdin,
    events: mpsc::UnboundedSender<AgentEvent>,
    reqs: Requests<Pending>,
    config: SessionConfig,
    model: Option<String>,
    effort: Option<String>,
    models: Vec<ModelInfo>,
    thread_id: Option<String>,
    turn_id: Option<String>,
    queue: VecDeque<Command>,
    /// Known skills (for `$name` detection) and the autocomplete items built from `skills/list`
    /// and `mcpServerStatus/list`.
    skills: Vec<Skill>,
    skill_items: Vec<CompletionItem>,
    mcp_items: Vec<CompletionItem>,
    /// Server requests awaiting a user decision: jsonrpc id string -> (raw id, kind, params).
    approvals: HashMap<String, (Value, ApprovalKind, Value)>,
}

async fn run(
    mut child: Child,
    tree: platform::Tree,
    stdin: ChildStdin,
    config: SessionConfig,
    mut commands: mpsc::UnboundedReceiver<Command>,
    mut lines: mpsc::UnboundedReceiver<Line>,
    events: mpsc::UnboundedSender<AgentEvent>,
) {
    let mut d = Driver {
        stdin,
        events,
        reqs: Requests::default(),
        model: config.model.clone(),
        effort: config.effort.clone(),
        models: Vec::new(),
        config,
        thread_id: None,
        turn_id: None,
        queue: VecDeque::new(),
        skills: Vec::new(),
        skill_items: Vec::new(),
        mcp_items: Vec::new(),
        approvals: HashMap::new(),
    };
    let init = d.reqs.request(
        Pending::Initialize,
        "initialize",
        json!({"clientInfo": {"name": "agentdeck", "title": "AgentDeck", "version": env!("CARGO_PKG_VERSION")}}),
    );
    d.write(&init).await;

    loop {
        tokio::select! {
            cmd = commands.recv() => match cmd {
                Some(Command::Shutdown) | None => break,
                Some(c) => d.handle_command(c).await,
            },
            line = lines.recv() => match line {
                Some(Line::Out(l)) => d.handle_line(&l).await,
                Some(Line::Err(l)) => d.emit(AgentEvent::Error { message: l }),
                Some(Line::OutClosed) | None => break,
            },
        }
    }
    let _ = d.stdin.shutdown().await;
    drop(d.stdin);
    // Windows gives more: past it the whole job dies, the agent's dev servers with it.
    let grace = std::time::Duration::from_millis(if cfg!(windows) { 5000 } else { 500 });
    let code = match tokio::time::timeout(grace, child.wait()).await {
        Ok(Ok(s)) => s.code(),
        _ => {
            tree.kill();
            let _ = child.kill().await;
            child.wait().await.ok().and_then(|s| s.code())
        }
    };
    let _ = d.events.send(AgentEvent::Exited { code });
}

impl Driver {
    fn emit(&self, e: AgentEvent) {
        let _ = self.events.send(e);
    }

    fn emit_completions(&self) {
        let mut items = self.skill_items.clone();
        items.extend(self.mcp_items.iter().cloned());
        self.emit(AgentEvent::Completions { items });
    }

    async fn write(&mut self, line: &str) {
        let mut buf = line.as_bytes().to_vec();
        buf.push(b'\n');
        if self.stdin.write_all(&buf).await.is_err() || self.stdin.flush().await.is_err() {
            // Child is gone; the stdout reader will end the session.
        }
    }

    async fn send_request(&mut self, kind: Pending, method: &str, params: Value) {
        let line = self.reqs.request(kind, method, params);
        self.write(&line).await;
    }

    fn ready(&self) -> bool {
        self.thread_id.is_some()
    }

    async fn start_turn(&mut self, thread: String, input: Value) {
        let mut params = json!({
            "threadId": thread,
            "input": input,
            "approvalPolicy": approval_policy_for(self.config.permission),
        });
        if let Some(m) = &self.model {
            params["model"] = json!(m);
        }
        if let Some(e) = &self.effort {
            params["effort"] = json!(e);
        }
        self.send_request(Pending::TurnStart, "turn/start", params).await;
    }

    async fn handle_command(&mut self, cmd: Command) {
        if !self.ready() && !matches!(cmd, Command::Approve { .. } | Command::SetModel { .. } | Command::SetPermission { .. }) {
            self.queue.push_back(cmd);
            return;
        }
        match cmd {
            Command::SendMessage(text) => {
                let Some(thread) = self.thread_id.clone() else {
                    return;
                };
                // `/compact` and `/review` have dedicated RPCs; never send them as a prompt.
                if let Some((method, params)) = slash_rpc(&text, &thread) {
                    self.send_request(Pending::TurnStart, method, params).await;
                    return;
                }
                let input = extras::turn_input(&text, &self.skills);
                self.start_turn(thread, input).await;
            }
            Command::SendMessageWithImages { text, images } => {
                let Some(thread) = self.thread_id.clone() else {
                    return;
                };
                let input = extras::turn_input_with_images(&text, &self.skills, &images);
                self.start_turn(thread, input).await;
            }
            Command::SetModel { model, effort } => {
                self.model = Some(model.clone());
                if effort.is_some() {
                    self.effort = effort.clone();
                }
                self.emit(AgentEvent::ModelChanged { model, effort: self.effort.clone() });
            }
            Command::SetPermission { permission } => {
                self.config.permission = permission;
                let covered: Vec<String> = self
                    .approvals
                    .iter()
                    .filter(|(_, (_, kind, _))| should_auto_approve(permission, kind))
                    .map(|(rid, _)| rid.clone())
                    .collect();
                for rid in covered {
                    self.approve(&rid, &ApprovalDecision::Allow).await;
                }
            }
            Command::Interrupt => {
                if let (Some(thread), Some(turn)) = (self.thread_id.clone(), self.turn_id.clone()) {
                    self.send_request(
                        Pending::Other,
                        "turn/interrupt",
                        json!({"threadId": thread, "turnId": turn}),
                    )
                    .await;
                }
            }
            Command::Approve {
                request_id,
                decision,
            } => self.approve(&request_id, &decision).await,
            Command::Shutdown => {}
        }
    }

    async fn approve(&mut self, request_id: &str, decision: &ApprovalDecision) {
        match self.approvals.remove(request_id) {
            Some((id, kind, params)) => {
                let line = rpc::response(&id, mapping::approval_result(&kind, decision, &params));
                self.write(&line).await;
            }
            None => self.emit(AgentEvent::Error {
                message: format!("unknown approval request {request_id}"),
            }),
        }
    }

    async fn flush_queue(&mut self) {
        while let Some(c) = self.queue.pop_front() {
            Box::pin(self.handle_command(c)).await;
        }
    }

    async fn handle_line(&mut self, line: &str) {
        match rpc::parse_line(line) {
            Some(Incoming::Response { id, result }) => self.handle_response(id, result).await,
            Some(Incoming::ServerRequest { id, method, params }) => {
                match mapping::map_server_request(&id, &method, &params) {
                    Some((kind, _)) if should_auto_approve(self.config.permission, &kind) => {
                        let line = rpc::response(
                            &id,
                            mapping::approval_result(&kind, &ApprovalDecision::Allow, &params),
                        );
                        self.write(&line).await;
                    }
                    Some((kind, req)) => {
                        self.approvals
                            .insert(req.request_id.clone(), (id, kind, params));
                        self.emit(AgentEvent::ApprovalRequested(req));
                    }
                    None => {
                        let line = rpc::error_response(
                            &id,
                            -32601,
                            &format!("unsupported request: {method}"),
                        );
                        self.write(&line).await;
                    }
                }
            }
            Some(Incoming::Notification { method, params }) => {
                if method == "turn/started" {
                    self.turn_id = mapping::turn_id(&params);
                } else if method == "turn/completed" {
                    self.turn_id = None;
                }
                for e in mapping::map_notification(&method, &params) {
                    self.emit(e);
                }
            }
            None => {}
        }
    }

    async fn handle_response(&mut self, id: i64, result: Result<Value, rpc::RpcError>) {
        let Some(kind) = self.reqs.take(id) else {
            return;
        };
        let result = match result {
            Ok(v) => v,
            Err(e) => {
                self.emit(AgentEvent::Error {
                    message: format!("{:?} failed: {}", kind, e.message),
                });
                if matches!(kind, Pending::TurnStart) {
                    self.emit(AgentEvent::TurnCompleted {
                        is_error: true,
                        error: Some(e.message),
                    });
                }
                if matches!(kind, Pending::ModelList) {
                    self.open_thread().await;
                }
                return;
            }
        };
        match kind {
            Pending::Initialize => {
                let n = rpc::notification("initialized", None);
                self.write(&n).await;
                // Always list models so the switcher has the live catalog, even when a
                // model was already chosen. No extra prompt is sent.
                self.send_request(Pending::ModelList, "model/list", json!({}))
                    .await;
            }
            Pending::ModelList => {
                self.models = extras::models_from_list(&result);
                if !self.models.is_empty() {
                    self.emit(AgentEvent::AvailableModels { models: self.models.clone() });
                }
                if self.model.is_none() {
                    self.model = self
                        .models
                        .iter()
                        .find(|m| m.is_default)
                        .or(self.models.first())
                        .map(|m| m.id.clone());
                }
                if self.model.is_none() {
                    self.emit(AgentEvent::Error {
                        message: "model/list returned no model".into(),
                    });
                }
                self.open_thread().await;
            }
            Pending::ThreadStart | Pending::ThreadResume => {
                let Some(tid) = result.pointer("/thread/id").and_then(Value::as_str) else {
                    self.emit(AgentEvent::Error {
                        message: "thread response without id".into(),
                    });
                    return;
                };
                self.thread_id = Some(tid.to_string());
                let model = result
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or(self.model.clone());
                self.emit(AgentEvent::SessionStarted {
                    session_id: tid.to_string(),
                    model,
                });
                let cwd = self.config.cwd.clone();
                self.send_request(Pending::SkillsList, "skills/list", json!({"cwds": [cwd]}))
                    .await;
                self.send_request(Pending::McpStatusList, "mcpServerStatus/list", json!({}))
                    .await;
                self.flush_queue().await;
            }
            Pending::TurnStart => {
                if let Some(t) = mapping::turn_id(&result) {
                    self.turn_id = Some(t);
                }
            }
            Pending::SkillsList => {
                let (skills, items): (Vec<_>, Vec<_>) =
                    extras::skills_from_list(&result).into_iter().unzip();
                self.skills = skills;
                self.skill_items = items;
                self.emit_completions();
            }
            Pending::McpStatusList => {
                self.mcp_items = extras::mcp_from_list(&result);
                self.emit_completions();
            }
            Pending::Other => {}
        }
    }

    async fn open_thread(&mut self) {
        let mut params = json!({
            "cwd": self.config.cwd,
            "approvalPolicy": approval_policy_for(self.config.permission),
            "sandbox": sandbox_for(self.config.permission),
        });
        if let Some(m) = &self.model {
            params["model"] = json!(m);
        }
        match self.config.resume.clone() {
            Some(id) => {
                params["threadId"] = json!(id);
                self.send_request(Pending::ThreadResume, "thread/resume", params)
                    .await;
            }
            None => {
                self.send_request(Pending::ThreadStart, "thread/start", params)
                    .await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_permission_updates_turn_policy_and_auto_approves() {
        use PermissionLevel::*;
        assert_eq!(approval_policy_for(Ask), "on-request");
        assert_eq!(approval_policy_for(AcceptEdits), "on-request");
        assert_eq!(approval_policy_for(Plan), "on-request");
        assert_eq!(approval_policy_for(AllowAll), "never");
        assert_eq!(sandbox_for(Ask), "read-only");
        assert_eq!(sandbox_for(Plan), "read-only");
        assert_eq!(sandbox_for(AcceptEdits), "workspace-write");
        assert_eq!(sandbox_for(AllowAll), "danger-full-access");

        let all = [
            ApprovalKind::Command,
            ApprovalKind::FileChange,
            ApprovalKind::Permissions,
            ApprovalKind::LegacyExec,
            ApprovalKind::LegacyPatch,
        ];
        for k in &all {
            assert!(should_auto_approve(AllowAll, k));
            assert!(!should_auto_approve(Ask, k));
            assert!(!should_auto_approve(Plan, k));
        }
        assert!(should_auto_approve(AcceptEdits, &ApprovalKind::FileChange));
        assert!(should_auto_approve(AcceptEdits, &ApprovalKind::LegacyPatch));
        assert!(!should_auto_approve(AcceptEdits, &ApprovalKind::Command));
        assert!(!should_auto_approve(AcceptEdits, &ApprovalKind::LegacyExec));
        assert!(!should_auto_approve(AcceptEdits, &ApprovalKind::Permissions));
    }
}
