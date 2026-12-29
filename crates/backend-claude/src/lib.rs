//! Claude Code backend: drives the official `claude` CLI over stream-json stdio,
//! so the user's Claude subscription is used. No API key, no token handling.

mod completions;
mod parse;
mod usage;

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use agentdeck_core::{
    ASK_TOOL, AgentBackend, AgentEvent, AgentKind, ApprovalDecision, Command, PLAN_TOOL, PermissionLevel, SessionConfig,
    SessionHandle, ToolServer, agents_tool, browser_call_is_free,
};
use agentdeck_core::platform;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

pub use parse::base64_encode;
use parse::{Mapper, PendingMap};

#[derive(Debug, Default)]
pub struct ClaudeBackend {
    /// Override the `claude` binary (else env `AGENTDECK_CLAUDE_BIN`, else `claude`).
    pub claude_bin: Option<PathBuf>,
}

impl ClaudeBackend {
    pub fn bin(&self) -> PathBuf {
        self.claude_bin
            .clone()
            .or_else(|| std::env::var_os("AGENTDECK_CLAUDE_BIN").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("claude"))
    }
}

/// Largest image file sent to Claude.
const MAX_IMAGE_BYTES: u64 = 20 * 1024 * 1024;

/// Read an attached image off the async runtime, refusing files over [`MAX_IMAGE_BYTES`].
async fn read_image(path: &std::path::Path) -> Result<Vec<u8>, String> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let name = path.display();
        let len = std::fs::metadata(&path)
            .map_err(|e| format!("cannot read image {name}: {e}"))?
            .len();
        if len > MAX_IMAGE_BYTES {
            return Err(format!("image {name} is larger than 20 MB, skipped"));
        }
        std::fs::read(&path).map_err(|e| format!("cannot read image {name}: {e}"))
    })
    .await
    .map_err(|e| format!("image read task failed: {e}"))?
}

fn permission_mode(p: PermissionLevel) -> &'static str {
    match p {
        PermissionLevel::Ask => "default",
        PermissionLevel::AcceptEdits => "acceptEdits",
        PermissionLevel::Plan => "plan",
        PermissionLevel::AllowAll => "bypassPermissions",
    }
}

/// Whether a `can_use_tool` request for `tool` is already covered by the current mode,
/// so it can be answered without asking the user.
/// A question or a plan is for the user to answer, whatever the mode.
pub fn should_auto_approve(level: PermissionLevel, tool: &str, input: &serde_json::Value) -> bool {
    if matches!(tool, ASK_TOOL | PLAN_TOOL) {
        return false;
    }
    // An agent it calls gets no more rights than this one has.
    if browser_call_is_free(tool, input) || agents_tool(tool).is_some() {
        return true;
    }
    match level {
        PermissionLevel::AllowAll => true,
        PermissionLevel::AcceptEdits => {
            matches!(tool, "Edit" | "Write" | "MultiEdit" | "NotebookEdit")
        }
        PermissionLevel::Ask | PermissionLevel::Plan => false,
    }
}

/// The servers as `--mcp-config` takes them. The user's own servers stay on.
fn mcp_config(servers: &[ToolServer]) -> String {
    let servers: serde_json::Map<String, serde_json::Value> = servers
        .iter()
        .map(|s| {
            let env: serde_json::Map<String, serde_json::Value> =
                s.env.iter().map(|(k, v)| (k.clone(), v.clone().into())).collect();
            (s.name.clone(), serde_json::json!({"type": "stdio", "command": s.command, "args": s.args, "env": env}))
        })
        .collect();
    serde_json::json!({ "mcpServers": servers }).to_string()
}

/// Command-line arguments for `claude` (exposed for tests).
fn build_args(config: &SessionConfig) -> Vec<String> {
    let mut a: Vec<String> = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--permission-prompt-tool",
        "stdio",
        "--permission-mode",
        permission_mode(config.permission),
    ]
    .map(String::from)
    .to_vec();
    if let Some(m) = &config.model {
        a.extend(["--model".into(), m.clone()]);
    }
    if let Some(e) = &config.effort {
        a.extend(["--effort".into(), e.clone()]);
    }
    if !config.tool_servers.is_empty() {
        a.extend(["--mcp-config".into(), mcp_config(&config.tool_servers)]);
    }
    if let Some(r) = &config.resume {
        a.extend(["--resume".into(), r.clone()]);
    }
    a
}

impl AgentBackend for ClaudeBackend {
    fn kind(&self) -> AgentKind {
        AgentKind::Claude
    }

    fn start(&self, config: SessionConfig) -> anyhow::Result<SessionHandle> {
        platform::check_folder(&self.bin(), &config.cwd)?;
        let mut child = platform::tokio_command(self.bin())
            .args(build_args(&config))
            .current_dir(&config.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                anyhow::anyhow!("failed to spawn claude ({}): {e}", self.bin().display())
            })?;

        let tree = platform::Tree::of(child.id(), &config.cwd);
        let mut stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");

        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<Command>();
        let (ev_tx, ev_rx) = mpsc::unbounded_channel::<AgentEvent>();
        let pending: PendingMap = Default::default();
        let current_perm = Arc::new(Mutex::new(config.permission));
        // Weak: the stdout reader must not keep stdin open once the UI drops the handle.
        let cmd_auto = cmd_tx.downgrade();

        // stdin writer
        let ev_w = ev_tx.clone();
        let pending_w = pending.clone();
        let perm_w = current_perm.clone();
        tokio::spawn(async move {
            // Autocomplete data: free control requests, answered before any user message.
            for (id, sub) in [
                (parse::INIT_REQUEST_ID, "initialize"),
                (parse::MCP_REQUEST_ID, "mcp_status"),
            ] {
                let line = parse::control_request_line(id, sub);
                if stdin.write_all(line.as_bytes()).await.is_err()
                    || stdin.write_all(b"\n").await.is_err()
                {
                    break;
                }
            }
            let _ = stdin.flush().await;
            while let Some(cmd) = cmd_rx.recv().await {
                let line = match cmd {
                    Command::SendMessage(text) => {
                        let _ = ev_w.send(AgentEvent::TurnStarted);
                        parse::user_message_line(&text)
                    }
                    Command::SendMessageWithImages { text, images } => {
                        let _ = ev_w.send(AgentEvent::TurnStarted);
                        let mut blocks = Vec::with_capacity(images.len());
                        for img in &images {
                            match read_image(&img.path).await {
                                Ok(bytes) => blocks.push((img.media_type.clone(), bytes)),
                                Err(message) => {
                                    let _ = ev_w.send(AgentEvent::Error { message });
                                }
                            }
                        }
                        if blocks.is_empty() && text.is_empty() {
                            let _ = ev_w.send(AgentEvent::TurnCompleted {
                                is_error: true,
                                error: Some("no readable image to send".into()),
                            });
                            continue;
                        }
                        parse::user_message_with_images_line(&text, &blocks)
                    }
                    Command::Approve {
                        request_id,
                        decision,
                    } => {
                        let p = pending_w.lock().unwrap().remove(&request_id);
                        parse::approval_line(&request_id, &decision, p.as_ref())
                    }
                    Command::Interrupt => parse::interrupt_line(&uuid::Uuid::new_v4().to_string()),
                    Command::SetModel { model, effort } => {
                        let id = format!("agentdeck-model-{}", uuid::Uuid::new_v4());
                        let mut req = serde_json::json!({"subtype":"set_model","model": model});
                        if let Some(e) = &effort {
                            req["effort"] = serde_json::json!(e);
                        }
                        let mut line = parse::control_request_with(&id, req);
                        if let Some(e) = effort {
                            line.push('\n');
                            line.push_str(&parse::control_request_with(
                                &format!("agentdeck-effort-{}", uuid::Uuid::new_v4()),
                                serde_json::json!({"subtype":"set_effort","effort": e}),
                            ));
                        }
                        line
                    }
                    Command::SetPermission { permission } => {
                        *perm_w.lock().unwrap() = permission;
                        parse::control_request_with(
                            &format!("agentdeck-perm-{}", uuid::Uuid::new_v4()),
                            serde_json::json!({
                                "subtype":"set_permission_mode",
                                "mode": permission_mode(permission)
                            }),
                        )
                    }
                    Command::Shutdown => break,
                };
                if stdin.write_all(line.as_bytes()).await.is_err()
                    || stdin.write_all(b"\n").await.is_err()
                    || stdin.flush().await.is_err()
                {
                    let _ = ev_w.send(AgentEvent::Error {
                        message: "claude stdin closed".into(),
                    });
                    return;
                }
            }
            // Shutdown or all senders dropped: closing stdin makes claude exit.
            drop(stdin);
        });

        // stderr: forward non-empty lines as Error events, capped to avoid spam.
        let ev_e = ev_tx.clone();
        let stderr_task = tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            let mut sent = 0;
            while let Ok(Some(l)) = lines.next_line().await {
                let l = l.trim();
                if l.is_empty() || parse::is_cli_notice(l) {
                    continue;
                }
                if sent < 20 {
                    sent += 1;
                    let _ = ev_e.send(AgentEvent::Error {
                        message: format!("claude stderr: {l}"),
                    });
                }
            }
        });

        // stdout reader + process supervisor
        tokio::spawn(async move {
            let mut mapper = Mapper::new(pending);
            let mut lines = BufReader::new(stdout).lines();
            loop {
                match lines.next_line().await {
                    Ok(Some(l)) => {
                        for ev in mapper.map_line(&l) {
                            if let AgentEvent::ApprovalRequested(req) = &ev
                                && should_auto_approve(*current_perm.lock().unwrap(), &req.tool, &req.input)
                                && let Some(tx) = cmd_auto.upgrade()
                                && tx
                                    .send(Command::Approve {
                                        request_id: req.request_id.clone(),
                                        decision: ApprovalDecision::Allow,
                                    })
                                    .is_ok()
                            {
                                continue;
                            }
                            let _ = ev_tx.send(ev);
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        let _ = ev_tx.send(AgentEvent::Error {
                            message: format!("stdout read error: {e}"),
                        });
                        break;
                    }
                }
            }
            // Give a closed-stdin child a moment to exit on its own, then kill.
            let code =
                match tokio::time::timeout(std::time::Duration::from_secs(5), child.wait()).await {
                    Ok(Ok(s)) => s.code(),
                    _ => {
                        // A wrapper may stand between us and claude.
                        tree.kill();
                        let _ = child.kill().await;
                        child.wait().await.ok().and_then(|s| s.code())
                    }
                };
            let _ = stderr_task.await;
            let _ = ev_tx.send(AgentEvent::Exited { code });
        });

        Ok(SessionHandle {
            kind: AgentKind::Claude,
            commands: cmd_tx,
            events: ev_rx,
        })
    }

    fn fetch_usage(
        &self,
    ) -> agentdeck_core::BoxFuture<anyhow::Result<agentdeck_core::UsageSnapshot>> {
        let bin = self.bin();
        Box::pin(async move {
            tokio::time::timeout(std::time::Duration::from_secs(15), fetch_usage(bin))
                .await
                .map_err(|_| anyhow::anyhow!("claude get_usage timed out"))?
        })
    }
}

/// Spawn `claude` without any prompt, ask `get_usage`, kill it. Spends no quota.
async fn fetch_usage(bin: PathBuf) -> anyhow::Result<agentdeck_core::UsageSnapshot> {
    // Stamp before spawn so a slow poll cannot overwrite a fresher push event.
    let fetched_at_ms = usage::now_ms();
    let cwd = platform::home_dir().unwrap_or_else(std::env::temp_dir);
    let mut child = platform::tokio_command(&bin)
        .args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
        ])
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| anyhow::anyhow!("failed to spawn claude ({}): {e}", bin.display()))?;
    let tree = platform::Tree::of(child.id(), &std::env::temp_dir());
    let mut stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let id = "agentdeck-usage";
    let mut line = parse::control_request_line(id, "get_usage");
    line.push('\n');
    stdin.write_all(line.as_bytes()).await?;
    stdin.flush().await?;
    let mut lines = BufReader::new(stdout).lines();
    let result = loop {
        let Some(l) = lines.next_line().await? else {
            break Err(anyhow::anyhow!("claude exited before answering get_usage"));
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&l) else {
            continue;
        };
        if v["type"] != "control_response" || v["response"]["request_id"] != id {
            continue;
        }
        if v["response"]["subtype"] != "success" {
            break Err(anyhow::anyhow!(
                "get_usage failed: {}",
                v["response"]["error"]
            ));
        }
        break usage::from_get_usage(&v["response"]["response"], fetched_at_ms).ok_or_else(
            || anyhow::anyhow!("get_usage: no rate limits available (not a subscription login?)"),
        );
    };
    drop(stdin);
    tree.kill();
    let _ = child.kill().await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args() {
        let mut c = SessionConfig::new("/tmp");
        c.model = Some("haiku".into());
        c.resume = Some("abc".into());
        c.permission = PermissionLevel::AcceptEdits;
        c.effort = Some("high".into());
        let a = build_args(&c).join(" ");
        assert!(a.contains("--effort high"));
        assert!(a.contains("--permission-prompt-tool stdio"));
        assert!(a.contains("--permission-mode acceptEdits"));
        assert!(a.contains("--model haiku"));
        assert!(a.ends_with("--resume abc"));
        assert!(!a.contains("--append-system-prompt"));
        assert!(!a.contains("--system-prompt"));
        assert!(!a.contains("--system-prompt-file"));
    }

    #[test]
    fn dynamic_permission_auto_approves_edits_and_allow_all() {
        use PermissionLevel::*;
        for tool in ["Edit", "Write", "MultiEdit", "NotebookEdit", "Bash"] {
            assert!(!should_auto_approve(Ask, tool, &serde_json::Value::Null));
            assert!(!should_auto_approve(Plan, tool, &serde_json::Value::Null));
        }
        for tool in ["Edit", "Write", "MultiEdit", "NotebookEdit"] {
            assert!(should_auto_approve(AcceptEdits, tool, &serde_json::Value::Null));
        }
        assert!(!should_auto_approve(AcceptEdits, "Bash", &serde_json::Value::Null));
        assert!(should_auto_approve(AllowAll, "Bash", &serde_json::Value::Null));
        assert!(should_auto_approve(AllowAll, "Edit", &serde_json::Value::Null));
        assert_eq!(permission_mode(AllowAll), "bypassPermissions");
    }

    #[test]
    fn the_browser_only_asks_for_what_acts_on_a_page() {
        let allowed = |tool: &str, input| should_auto_approve(PermissionLevel::Ask, tool, &input);
        let none = serde_json::Value::Null;
        assert!(allowed("mcp__agentdeck_browser__read", none.clone()));
        assert!(allowed("mcp__agentdeck_browser__open", serde_json::json!({"url": "http://localhost:3000/a"})));
        assert!(!allowed("mcp__agentdeck_browser__open", serde_json::json!({"url": "https://example.com"})));
        assert!(!allowed("mcp__agentdeck_browser__open", serde_json::json!({"url": "http://localhost@example.com"})));
        assert!(!allowed("mcp__agentdeck_browser__click", none.clone()));
        assert!(!allowed("mcp__agentdeck_browser__evaluate", none.clone()));
        assert!(!allowed("mcp__other__read", none));

        let mut c = SessionConfig::new("/tmp");
        assert!(!build_args(&c).join(" ").contains("--mcp-config"));
        c.tool_servers.push(ToolServer {
            name: "agentdeck_browser".into(),
            command: "/a b/agentdeck".into(),
            args: vec!["browser-mcp".into()],
            env: vec![("K".into(), "v".into())],
        });
        let args = build_args(&c);
        let at = args.iter().position(|a| a == "--mcp-config").unwrap();
        let v: serde_json::Value = serde_json::from_str(&args[at + 1]).unwrap();
        assert_eq!(v["mcpServers"]["agentdeck_browser"]["command"], "/a b/agentdeck");
        assert_eq!(v["mcpServers"]["agentdeck_browser"]["env"]["K"], "v");
    }

    #[test]
    fn pure_cli_wrapper_user_message_is_verbatim() {
        let line = parse::user_message_line("hello /compact");
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["message"]["content"], "hello /compact");
        assert!(v.get("system").is_none());
        let usage = parse::control_request_line("agentdeck-usage", "get_usage");
        assert!(!usage.contains("prompt"));
        let init = parse::control_request_line(parse::INIT_REQUEST_ID, "initialize");
        assert!(!init.contains("system"));
        let args = build_args(&SessionConfig::new("/tmp")).join(" ");
        assert!(!args.contains("system-prompt"));
    }
}
